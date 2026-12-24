//! Blocking HTTP/1.1 over std::net. One exchange per TCP connection.
//! Headers are UTF-8. Bodies are arbitrary bytes. HTTPS verifies certificates.
use std::net
use std::str::{split_once, strip_prefix}
use std::ascii::{equal_ignore_case as same, is_digit, is_hex_digit, is_letter, parse_uint}

/// Ordered header pairs. Repeated fields such as Set-Cookie stay separate.
pub alias Headers = Vec[(Str, Str)]
/// Protocol errors are distinct from transport errors and HTTP status codes.
pub alias Result[T] = [#Ok(T) | #HttpError(Str) | #IoError(Str) | #Closed | #Timeout]
alias Check[T] = [#Ok(T) | #HttpError(Str)]

/// A parsed HTTP URL. The target includes the query, without the fragment.
pub type Url = { secure: Bool, authority: Str, address: Str, target: Str }
/// An incoming request (origin form or OPTIONS *) with a decoded transfer body.
pub type Request = { method: Str, target: Str, headers: Headers, body: Array[u8] }
/// A final response. Even 4xx and 5xx statuses are successful exchanges.
pub type Response = { status: Int, headers: Headers, body: Array[u8] }

const MAX_HEAD: usize = 32768
const MAX_BODY: usize = 8388608
const MAX_FIELDS: usize = 100
const MAX_CHUNK_META: usize = 65536
const DEFAULT_TIMEOUT: u64 = 5000
const READ_SIZE: usize = 8192

/// Create an empty list of headers. Add pairs using push.
pub fn headers() -> Headers { Vec.new[(Str, Str)]() }

/// Decode a UTF-8 body without silently replacing invalid bytes.
pub fn text(body: Array[u8]) -> [#Ok(Str) | #HttpError(Str)] {
    match Str.from_utf8(body) {
        #Ok(s) => #Ok(s)
        #InvalidUtf8(at) => #HttpError("invalid UTF-8 at byte {at}")
    }
}

fn part(data: Array[u8], start: usize, end: usize) -> Check[Array[u8]] {
    if start > end or end > data.len() {
        return #HttpError("invalid message boundary")
    }
    #Ok(data.slice(start..end))
}

fn number(data: Array[u8], base: usize, limit: usize) -> Check[usize] {
    let n = data.parse_uint(base, limit)
    if n == null { return #HttpError("invalid or oversized number") }
    #Ok(n)
}

/// Return the first matching value, ignoring ASCII name case.
pub fn header(fields: Headers, name: Str) -> Str? {
    for (key, value) in fields {
        if key.same(name) { return value }
    }
    null
}

// HTTP tokens allow these punctuation bytes in addition to ASCII letters and digits.
fn token_byte(c: u8) -> Bool {
    match c {
        33 | 35 | 36 | 37 | 38 | 39 | 42 | 43 | 45 | 46 | 94 | 95 | 96 | 124 | 126 => true
        _ => c.is_digit() or c.is_letter()
    }
}

fn token_end(b: Array[u8], start: usize) -> usize {
    let mut i = start
    while i < b.len() and b[i].token_byte() { i = i + 1 }
    i
}

fn token(s: Str) -> Bool {
    not s.is_empty() and s.as_bytes().token_end(0) == s.byte_len()
}

fn space(c: u8) -> Bool { c == 32 or c == 9 }

fn skip_space(b: Array[u8], start: usize) -> usize {
    let mut i = start
    while i < b.len() and b[i].space() { i = i + 1 }
    i
}

fn valid_value(b: Array[u8]) -> Bool {
    for i in 0..b.len() {
        if (b[i] < 32 and b[i] != 9) or b[i] == 127 { return false }
    }
    true
}

// Optional whitespace is exactly SP or HTAB. Unicode trim() would
// silently discard characters such as a nonbreaking space in a value.
fn field_value(value: Str) -> Check[Str] {
    let b = value.as_bytes()
    let start = b.skip_space(0)
    let mut end = b.len()
    while end > start and b[end - 1].space() { end = end - 1 }
    if start == 0 and end == b.len() { return #Ok(value) }
    text(b.part(start, end)?)
}

fn parse_field(row: Array[u8]) -> Check[(Str, Str)] {
    if not row.valid_value() { return #HttpError("invalid header line") }
    let line = row.text()?
    let (name, value) = line.split_once(':') ?? ("", "")
    if not name.token() { return #HttpError("invalid header name") }
    #Ok((name, value.field_value()?))
}

// Preserve the authority on the wire. Add the default port only to the
// socket address. A colon within an IPv6 literal is never a port separator.
fn address_for(host: Str, secure: Bool) -> Check[Str] {
    let bracketed = host.strip_prefix('[')
    let mut port: Str? = null
    if bracketed != null {
        let (ip, tail) = bracketed.split_once(']') ?? ("", "")
        if not net.is_ipv6(ip) { return #HttpError("invalid IPv6 host") }
        if not tail.is_empty() {
            port = tail.strip_prefix(':')
            if port == null { return #HttpError("invalid authority") }
        }
    } else {
        let parts = host.split_once(':')
        let (name, suffix) = parts ?? (host, "")
        if name.is_empty() { return #HttpError("missing host") }
        for c in name.bytes() {
            if not (c.is_letter() or c.is_digit() or c == 45 or c == 46 or c == 95) {
                return #HttpError("invalid host")
            }
        }
        if parts != null { port = suffix }
    }
    if port == null { return #Ok(if secure { host + ":443" } else { host + ":80" }) }
    if port.as_bytes().number(10, 65535)? == 0 { return #HttpError("invalid port") }
    #Ok(host)
}

// Keep escaped delimiters intact. The two bytes following '%' must be hex.
fn valid_target(path: Str) -> Bool {
    if path.get(0) != '/' { return false }
    let b = path.as_bytes()
    for (i, c) in path.char_indices() {
        if c <= ' ' or c > '~' or c == '#' or c == '\\' { return false }
        if c != '%' { continue }
        if i + 2 >= b.len() or not b[i + 1].is_hex_digit() or not b[i + 2].is_hex_digit() {
            return false
        }
    }
    true
}

/// Split an absolute HTTP or HTTPS URL with an ASCII path and query.
pub fn parse_url(url: Str) -> [#Ok(Url) | #HttpError(Str)] {
    if url.byte_len() > MAX_HEAD { return #HttpError("URL too large") }
    let (scheme, rest) = url.split_once("://") ?? ("", "")
    let secure = scheme.same("https")
    if not secure and not scheme.same("http") { return #HttpError("expected HTTP or HTTPS") }

    // Split the query first so a slash inside it cannot become the path.
    let (resource, _) = rest.split_once('#') ?? (rest, "")
    let query = resource.split_once('?')
    let (base, params) = query ?? (resource, "")
    let (host, path) = base.split_once('/') ?? (base, "")
    let address = host.address_for(secure)?
    let target = if query == null { "/{path}" } else { "/{path}?{params}" }
    if not target.valid_target() { return #HttpError("invalid request target") }
    #Ok(Url { secure: secure, authority: host, address: address, target: target })
}

// A single cursor survives interim responses and chunk boundaries.
// Only line bytes consume the metadata budget, including both CR and LF.
type Reader = { sock: TcpStream, buf: Array[u8], pos: usize, budget: usize }

fn reader(sock: TcpStream) -> Reader {
    Reader { sock: sock, buf: Array.empty[u8](), pos: 0, budget: MAX_HEAD }
}

interface MessageInput {
    effect fn line(mut self) -> Result[Array[u8]]
    effect fn transfer(mut self, mut out: Buffer, count: usize) -> Result[()]
}

effect fn refill(mut input: Reader) -> Result[()] {
    input.buf = input.sock.read(READ_SIZE)?
    input.pos = 0
    if input.buf.len() == 0 { return #HttpError("truncated HTTP message") }
    #Ok(())
}

impl MessageInput for Reader {
    effect fn line(mut self) -> Result[Array[u8]] {
        let mut out = Buffer.new()
        let mut cr = false
        while self.budget > 0 {
            if self.pos == self.buf.len() { self.refill()? }
            let c = self.buf[self.pos]
            self.pos = self.pos + 1
            self.budget = self.budget - 1
            if cr {
                if c != 10 { return #HttpError("expected LF after CR") }
                return #Ok(out.to_array())
            }
            if c == 10 { return #HttpError("bare LF in HTTP line") }
            if c == 13 { cr = true } else { out.push(c) }
        }
        #HttpError("HTTP metadata too large")
    }

    effect fn transfer(mut self, mut out: Buffer, count: usize) -> Result[()] {
        let mut left = count
        while left > 0 {
            if self.pos == self.buf.len() { self.refill()? }
            let available = self.buf.len() - self.pos
            let take = if left < available { left } else { available }
            out.extend_from_array(self.buf.part(self.pos, self.pos + take)?)
            self.pos = self.pos + take
            left = left - take
        }
        #Ok(())
    }
}

// One framing choice prevents Content-Length and Transfer-Encoding from
// silently overriding each other. Only responses can default to EOF.
alias Framing = [#Unspecified | #Length(usize) | #Chunked]
type Head = { fields: Headers, framing: Framing }

effect fn read_fields(mut input: Reader, request_side: Bool, modern: Bool) -> Result[Head] {
    let mut fields = headers()
    let mut framing: Framing = #Unspecified
    let mut host = false
    loop {
        let row = input.line()?
        if row.len() == 0 { break }
        if fields.len() >= MAX_FIELDS { return #HttpError("too many headers") }
        let (key, value) = row.parse_field()?
        if key.same("Content-Length") or key.same("Transfer-Encoding") {
            if framing != #Unspecified { return #HttpError("ambiguous body length") }
            if key.same("Content-Length") {
                framing = #Length(value.as_bytes().number(10, 18446744073709551615)?)
            } else if modern and value.same("chunked") {
                framing = #Chunked
            } else { return #HttpError("unsupported transfer encoding") }
        } else if request_side and key.same("Host") {
            if host { return #HttpError("duplicate Host") }
            let _ = value.address_for(false)?
            host = true
        } else if key.same("Upgrade") or (request_side and key.same("Expect")) {
            return #HttpError("unsupported handshake")
        }
        fields.push((key, value))
    }
    if request_side and modern and not host { return #HttpError("missing Host") }
    #Ok(Head { fields: fields, framing: framing })
}

// Chunk extensions are ignored only after checking token and quoted-string
// boundaries. A quoted semicolon or escaped quote belongs to the value.
fn chunk_size(row: Array[u8], limit: usize) -> Check[usize] {
    let n = row.len()
    let mut i: usize = 0
    while i < n and row[i] != 59 and not row[i].space() { i = i + 1 }
    let size = (row.part(0, i)?).number(16, limit)?
    if not row.valid_value() { return #HttpError("invalid chunk extension") }
    while i < n {
        i = row.skip_space(i)
        if i == n or row[i] != 59 { return #HttpError("expected chunk extension") }
        let name = row.skip_space(i + 1)
        i = row.token_end(name)
        if i == name { return #HttpError("empty chunk extension") }
        let eq = row.skip_space(i)
        if eq == n or row[eq] != 61 { continue }
        let value = row.skip_space(eq + 1)
        if value < n and row[value] == 34 {
            i = value + 1
            while i < n and row[i] != 34 {
                if row[i] == 92 { i = i + 1 }
                i = i + 1
            }
            if i >= n { return #HttpError("unclosed chunk extension") }
            i = i + 1
        } else {
            i = row.token_end(value)
            if i == value { return #HttpError("missing chunk extension value") }
        }
    }
    #Ok(size)
}

fn reserved(name: Str) -> Bool {
    name.same("Content-Length") or name.same("Transfer-Encoding") or name.same("Trailer") or
    name.same("Host") or name.same("Connection") or name.same("Upgrade") or name.same("Expect")
}

effect fn chunks(mut input: Reader, limit: usize) -> Result[Array[u8]] {
    input.budget = MAX_CHUNK_META
    let mut out = Buffer.new()
    loop {
        let count = (input.line()?).chunk_size(limit - out.len())?
        if count == 0 { break }
        input.transfer(mut out, count)?
        if (input.line()?).len() != 0 { return #HttpError("missing chunk terminator") }
    }
    // Never merge trailers into the head used for framing or routing.
    loop {
        let row = input.line()?
        if row.len() == 0 { break }
        let (key, _) = match row.parse_field() {
            #Ok(field) => field
            #HttpError(reason) => { return #HttpError("invalid trailer: {reason}") }
        }
        if key.reserved() { return #HttpError("invalid trailer") }
    }
    #Ok(out.to_array())
}

effect fn read_body(mut input: Reader, framing: Framing, limit: usize) -> Result[Array[u8]] {
    let mut out = Buffer.new()
    match framing {
        #Chunked => { return input.chunks(limit) }
        #Length(n) => {
            if n > limit { return #HttpError("body too large") }
            input.transfer(mut out, n)?
        }
        #Unspecified => {
            if input.buf.len() - input.pos > limit { return #HttpError("body too large") }
            out.extend_from_array(input.buf.part(input.pos, input.buf.len())?)
            loop {
                let piece = input.sock.read(READ_SIZE)?
                if piece.len() == 0 { break }
                if piece.len() > limit - out.len() { return #HttpError("body too large") }
                out.extend_from_array(piece)
            }
        }
    }
    #Ok(out.to_array())
}

fn modern_version(version: Str) -> Check[Bool] {
    match version {
        "HTTP/1.1" => #Ok(true)
        "HTTP/1.0" => #Ok(false)
        _ => #HttpError("expected HTTP/1.0 or HTTP/1.1")
    }
}

fn valid_method(method: Str) -> Bool {
    method.byte_len() <= MAX_HEAD and method.token() and method != "CONNECT"
}

/// Read one request. Set the stream timeout first and close after responding.
pub effect fn read_request(sock: TcpStream) -> Result[Request] {
    let mut input = sock.reader()
    // Request-line separators must each be one literal space.
    let line = text(input.line()?)?
    let (method, rest) = line.split_once(' ') ?? ("", "")
    let (path, version) = rest.split_once(' ') ?? ("", "")
    let star = method == "OPTIONS" and path == "*"
    if not method.valid_method() or not (star or path.valid_target()) {
        return #HttpError("invalid method or target")
    }
    let modern = version.modern_version()?
    let head = input.read_fields(true, modern)?
    let body = if head.framing == #Unspecified { Array.empty[u8]() }
        else { input.read_body(head.framing, MAX_BODY)? }
    #Ok(Request { method: method, target: path, headers: head.fields, body: body })
}

fn status_line(row: Array[u8]) -> Check[(Bool, Int)] {
    if row.len() < 12 or row[8] != 32 or (row.len() > 12 and row[12] != 32) or not row.valid_value() {
        return #HttpError("invalid status line")
    }
    // Reason phrases can contain arbitrary high bytes. Decode only the version.
    let version = text(row.part(0, 8)?)?
    let modern = version.modern_version()?
    let code = (row.part(9, 12)?).number(10, 599)?
    if code < 100 or code == 101 { return #HttpError("unsupported status") }
    #Ok((modern, code.trunc_to_int()))
}

/// Read the final response. HEAD and 304 may describe a representation
/// length without sending its bytes. Interim responses share the head budget.
pub effect fn read_response(sock: TcpStream, method: Str) -> Result[Response] {
    if not method.valid_method() { return #HttpError("invalid method") }
    let mut input = sock.reader()
    loop {
        let (modern, code) = (input.line()?).status_line()?
        let head = input.read_fields(false, modern)?
        if (code < 200 or code == 204) and head.framing != #Unspecified {
            return #HttpError("body framing forbidden for this status")
        }
        if code < 200 { continue }
        let mut body = Array.empty[u8]()
        if method != "HEAD" and code != 204 and code != 304 {
            // A 205 can be framed, but its decoded payload must be empty.
            let limit: usize = if code == 205 { 0 } else { MAX_BODY }
            body = input.read_body(head.framing, limit)?
        }
        return #Ok(Response { status: code, headers: head.fields, body: body })
    }
}

// Build and validate the entire head before opening a client connection
// or writing to a server stream. Count only fields actually emitted.
fn outgoing(start: Str, host: Str?, fields: Headers, length: usize?) -> Check[Array[u8]] {
    let routing: usize = if host == null { 0 } else { 1 }
    let framing: usize = if length == null { 0 } else { 1 }
    // One Connection field is always present.
    if fields.len() + routing + framing + 1 > MAX_FIELDS { return #HttpError("too many headers") }
    let mut out = Buffer.from_str(start)
    if host != null {
        out.push_str("Host: {host}\r\n")
    }
    for (name, value) in fields {
        if name.byte_len() > MAX_HEAD or value.byte_len() > MAX_HEAD or out.len() > MAX_HEAD {
            return #HttpError("headers too large")
        }
        if not name.token() or not value.as_bytes().valid_value() { return #HttpError("invalid header") }
        if name.reserved() { return #HttpError("reserved header: {name}") }
        out.push_str("{name}: {value}\r\n")
    }
    if length != null {
        out.push_str("Content-Length: {length}\r\n")
    }
    out.extend_from_array(b"Connection: close\r\n\r\n")
    if out.len() > MAX_HEAD { return #HttpError("headers too large") }
    #Ok(out.to_array())
}

effect fn write_message(sock: TcpStream, head: Array[u8], body: Array[u8]) -> Result[()] {
    sock.write(head)?
    if body.len() > 0 { sock.write(body)? }
    #Ok(())
}

/// Send one final response. For HEAD supply the normal representation to
/// compute its length. The caller closes the connection after this call.
pub effect fn respond(sock: TcpStream, req: Request, status: Int, fields: Headers, body: Array[u8]) -> Result[()] {
    if status < 200 or status > 599 { return #HttpError("invalid final status") }
    if body.len() > MAX_BODY { return #HttpError("body too large") }
    let omit = status == 204 or status == 304
    if (omit or status == 205) and body.len() > 0 { return #HttpError("status forbids a body") }
    let length: usize? = if omit { null } else { body.len() }
    let head = outgoing("HTTP/1.1 {status} \r\n", null, fields, length)?
    sock.write_message(head, if req.method == "HEAD" { Array.empty[u8]() } else { body })
}

/// Accept one HTTPS connection using a leaf-first PEM chain and unencrypted PEM key.
pub effect fn accept_tls(listener: TcpListener, chain: Array[u8], key: Array[u8]) -> Result[TcpStream] {
    net.accept_tls(listener, chain, key)
}

effect fn exchange(sock: TcpStream, method: Str, head: Array[u8], body: Array[u8], timeout_ms: u64) -> Result[Response] {
    sock.set_read_timeout(timeout_ms)?
    sock.write_message(head, body)?
    sock.read_response(method)
}

effect fn send_request(method: Str, url: Str, fields: Headers, body: Array[u8], timeout_ms: u64, ca: Array[u8]) -> Result[Response] {
    if not method.valid_method() { return #HttpError("invalid method") }
    if timeout_ms == 0 { return #HttpError("expected a positive read timeout") }
    if body.len() > MAX_BODY { return #HttpError("body too large") }
    let endpoint = url.parse_url()?
    let start = "{method} {endpoint.target} HTTP/1.1\r\n"
    let omit = match method {
        "GET" | "HEAD" | "DELETE" | "OPTIONS" => body.len() == 0
        _ => false
    }
    let length: usize? = if omit { null } else { body.len() }
    let head = outgoing(start, endpoint.authority, fields, length)?
    let sock = if endpoint.secure {
        net.connect_tls(endpoint.address, timeout_ms, ca)?
    } else {
        if ca.len() > 0 { return #HttpError("a custom CA requires https://") }
        net.connect(endpoint.address)?
    }
    // Close even when setting the timeout, writing or reading failed.
    let result = sock.exchange(method, head, body, timeout_ms)
    let _ = sock.close()
    result
}

/// Set a positive per-read timeout, including TLS negotiation. DNS and TCP
/// setup use system defaults. Redirects are returned to the caller.
pub effect fn request_timeout(method: Str, url: Str, fields: Headers, body: Array[u8], timeout_ms: u64) -> Result[Response] {
    send_request(method, url, fields, body, timeout_ms, Array.empty[u8]())
}

/// Verify HTTPS against only the supplied PEM CA bundle.
pub effect fn request_with_ca(method: Str, url: Str, fields: Headers, body: Array[u8], ca: Array[u8]) -> Result[Response] {
    if ca.len() == 0 { return #HttpError("expected a PEM CA bundle") }
    send_request(method, url, fields, body, DEFAULT_TIMEOUT, ca)
}

/// Send one HTTP or HTTPS request with a five-second timeout per read.
pub effect fn request(method: Str, url: Str, fields: Headers, body: Array[u8]) -> Result[Response] {
    request_timeout(method, url, fields, body, DEFAULT_TIMEOUT)
}

/// Fetch an HTTP or HTTPS URL without following redirects.
pub effect fn get(url: Str) -> Result[Response] {
    request("GET", url, headers(), Array.empty[u8]())
}

/// Fetch response headers without reading a body, even when Content-Length is present.
pub effect fn head(url: Str) -> Result[Response] {
    request("HEAD", url, headers(), Array.empty[u8]())
}

/// Query the communication options for a resource. Inspect the Allow header when present.
pub effect fn options(url: Str) -> Result[Response] {
    request("OPTIONS", url, headers(), Array.empty[u8]())
}

/// Request deletion of a resource without sending a body.
pub effect fn delete(url: Str) -> Result[Response] {
    request("DELETE", url, headers(), Array.empty[u8]())
}

effect fn send_body(method: Str, url: Str, content_type: Str, body: Array[u8]) -> Result[Response] {
    let mut fields = headers()
    fields.push(("Content-Type", content_type))
    request(method, url, fields, body)
}

/// Post a binary body with the supplied Content-Type.
pub effect fn post(url: Str, content_type: Str, body: Array[u8]) -> Result[Response] {
    send_body("POST", url, content_type, body)
}

/// Create or replace a resource with the supplied representation.
pub effect fn put(url: Str, content_type: Str, body: Array[u8]) -> Result[Response] {
    send_body("PUT", url, content_type, body)
}

/// Apply a partial update using the server's supported patch media type.
pub effect fn patch(url: Str, content_type: Str, body: Array[u8]) -> Result[Response] {
    send_body("PATCH", url, content_type, body)
}
