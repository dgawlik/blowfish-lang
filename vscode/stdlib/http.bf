//! Blocking HTTP/1.1 over std::net. One exchange per TCP connection.
//! Headers are UTF-8. Bodies are arbitrary bytes. HTTPS verifies certificates.
use std::net

/// Ordered header pairs. Repeated fields such as Set-Cookie stay separate.
pub alias Headers = Vec[(Str, Str)]
/// Protocol errors are distinct from transport errors and HTTP status codes.
pub alias Result[T] = [#Ok(T) | #HttpError(Str) | #IoError(Str) | #Closed | #Timeout]
alias Check[T] = [#Ok(T) | #HttpError(Str)]

/// A parsed HTTP URL. The target includes the query, without the fragment.
pub type Url = { secure: Bool, authority: Str, address: Str, target: Str }
/// An incoming origin-form request with a decoded transfer body.
pub type Request = { method: Str, target: Str, headers: Headers, body: Bytes }
/// A final response. Even 4xx and 5xx statuses are successful exchanges.
pub type Response = { status: Int, headers: Headers, body: Bytes }

const MAX_HEAD: usize = 32768
const MAX_BODY: usize = 8388608
const MAX_FIELDS: usize = 100
const READ_SIZE: usize = 8192

/// Create an empty list of headers. Add pairs using push.
pub fn headers() -> Headers { Vec.new[(Str, Str)]() }

/// Decode a UTF-8 body without silently replacing invalid bytes.
pub fn text(body: Bytes) -> [#Ok(Str) | #HttpError(Str)] {
    match Str.from_utf8(body) {
        #Ok(s) => #Ok(s)
        #InvalidUtf8(at) => #HttpError("invalid UTF-8 at byte {at}")
    }
}

fn part(data: Bytes, start: usize, end: usize) -> Check[Bytes] {
    match data.slice(start..end) {
        #Ok(view) => #Ok(view)
        #OutOfBounds => #HttpError("invalid message boundary")
    }
}

fn lower(c: u8) -> u8 {
    if c >= 65 and c <= 90 { c + 32 } else { c }
}

fn same(a: Str, b: Str) -> Bool {
    if a.len() != b.len() { return false }
    let x = Bytes.from(a)
    let y = Bytes.from(b)
    for i in 0..x.len() {
        if lower(x[i]) != lower(y[i]) { return false }
    }
    true
}

/// Return the first matching header value, ignoring ASCII name case.
pub fn header(fields: Headers, name: Str) -> Str? {
    for (key, value) in fields {
        if same(key, name) { return value }
    }
    null
}

fn digit(c: u8) -> Bool { c >= 48 and c <= 57 }
fn letter(c: u8) -> Bool { lower(c) >= 97 and lower(c) <= 122 }
fn token_byte(c: u8) -> Bool {
    match c {
        33 | 35 | 36 | 37 | 38 | 39 | 42 | 43 | 45 | 46 | 94 | 95 | 96 | 124 | 126 => true
        _ => letter(c) or digit(c)
    }
}

fn token(s: Str) -> Bool {
    let b = Bytes.from(s)
    for i in 0..b.len() {
        if not token_byte(b[i]) { return false }
    }
    b.len() > 0
}

fn valid_value(b: Bytes) -> Bool {
    for i in 0..b.len() {
        if (b[i] < 32 and b[i] != 9) or b[i] == 127 { return false }
    }
    true
}

fn space(c: u8) -> Bool { c == 32 or c == 9 }

fn find(b: Bytes, start: usize, c: u8) -> usize {
    let mut i = start
    while i < b.len() and b[i] != c { i = i + 1 }
    i
}

// Check the bound before multiplying, even in unchecked release builds.
fn number(b: Bytes, base: usize, limit: usize) -> Check[usize] {
    if b.len() == 0 { return #HttpError("empty number") }
    let mut n: usize = 0
    for i in 0..b.len() {
        let c = lower(b[i])
        let d: usize = if digit(c) { c - 48 } else if c >= 97 and c <= 102 {
            c - 97 + 10
        } else { return #HttpError("invalid number") }
        if d >= base or d > limit or n > (limit - d) / base {
            return #HttpError("invalid or oversized number")
        }
        n = n * base + d
    }
    #Ok(n)
}

fn address_for(host: Str, secure: Bool) -> Check[Str] {
    let b = Bytes.from(host)
    let n = b.len()
    if n == 0 { return #HttpError("missing host") }
    let mut end: usize = 0
    if b[0] == 91 {
        end = find(b, 1, 93)
        if end == n or end <= 1 or find(b, 1, 58) >= end {
            return #HttpError("invalid bracketed host")
        }
        for i in 1..end {
            let c = lower(b[i])
            if not (digit(c) or (c >= 97 and c <= 102) or c == 58 or c == 46) {
                return #HttpError("invalid IPv6 host")
            }
        }
        end = end + 1
    } else {
        end = find(b, 0, 58)
        if end == 0 { return #HttpError("missing host") }
        for i in 0..end {
            let c = b[i]
            if not (letter(c) or digit(c) or c == 45 or c == 46 or c == 95) {
                return #HttpError("invalid host")
            }
        }
    }
    if end == n {
        if secure { return #Ok(host + ":443") }
        return #Ok(host + ":80")
    }
    if b[end] != 58 { return #HttpError("invalid authority") }
    let port = number(part(b, end + 1, n)?, 10, 65535)?
    if port == 0 { return #HttpError("invalid port") }
    #Ok(host)
}

fn valid_target(b: Bytes) -> Bool {
    if b.len() == 0 or b[0] != 47 { return false }
    for i in 0..b.len() {
        if b[i] <= 32 or b[i] >= 127 or b[i] == 35 or b[i] == 92 { return false }
    }
    true
}

/// Split an absolute HTTP or HTTPS URL. Supply a percent-encoded ASCII path and query.
pub fn parse_url(url: Str) -> [#Ok(Url) | #HttpError(Str)] {
    let b = Bytes.from(url)
    if b.len() > MAX_HEAD { return #HttpError("URL too large") }
    let secure = b.len() >= 8 and same(text(part(b, 0, 8)?)?, "https://")
    if not secure and (b.len() < 7 or not same(text(part(b, 0, 7)?)?, "http://")) {
        return #HttpError("expected an http:// or https:// URL")
    }
    let start: usize = if secure { 8 } else { 7 }
    let end = find(b, start, 35)
    let mut i: usize = start
    while i < end and b[i] != 47 and b[i] != 63 { i = i + 1 }
    let host = text(part(b, start, i)?)?
    let address = address_for(host, secure)?
    let suffix = text(part(b, i, end)?)?
    let target = if i == end or b[i] == 63 { "/" + suffix } else { suffix }
    if not valid_target(Bytes.from(target)) { return #HttpError("invalid request target") }
    #Ok(Url { secure: secure, authority: host, address: address, target: target })
}

// Keep unread bytes across message boundaries (including interim responses).
// Each byte is scanned once, even when CR and LF arrive in separate reads.
effect fn line(sock: TcpStream, mut buf: Bytes, mut pos: usize, mut budget: usize) -> Result[Bytes] {
    let mut out = Bytes.new()
    let mut cr = false
    while budget > 0 {
        if pos == buf.len() {
            buf = sock.read(READ_SIZE)?
            pos = 0
            if buf.len() == 0 { return #HttpError("truncated HTTP line") }
        }
        let c = buf[pos]
        pos = pos + 1
        budget = budget - 1
        if cr {
            if c != 10 { return #HttpError("expected LF after CR") }
            return #Ok(out)
        }
        if c == 10 { return #HttpError("bare LF in HTTP line") }
        if c == 13 { cr = true } else { out.push(c) }
    }
    #HttpError("HTTP metadata too large")
}

fn parse_field(b: Bytes) -> Check[(Str, Str)] {
    let colon = find(b, 0, 58)
    if colon == b.len() or not valid_value(b) { return #HttpError("invalid header line") }
    let name = text(part(b, 0, colon)?)?
    if not token(name) { return #HttpError("invalid header name") }
    let mut start = colon + 1
    let mut end = b.len()
    while start < end and space(b[start]) { start = start + 1 }
    while end > start and space(b[end - 1]) { end = end - 1 }
    #Ok((name, text(part(b, start, end)?)?))
}

type Head = { fields: Headers, chunked: Bool, size: usize? }

effect fn read_fields(sock: TcpStream, mut buf: Bytes, mut pos: usize, mut budget: usize,
                      request_side: Bool, modern: Bool) -> Result[Head] {
    let mut fields = headers()
    let mut chunked = false
    let mut size: usize? = null
    let mut host = false
    while true {
        let row = line(sock, mut buf, mut pos, mut budget)?
        if row.len() == 0 { break }
        if fields.len() >= MAX_FIELDS { return #HttpError("too many headers") }
        let (key, value) = parse_field(row)?
        if same(key, "Content-Length") {
            if size != null or chunked { return #HttpError("ambiguous body length") }
            size = number(Bytes.from(value), 10, 18446744073709551615)?
        } else if same(key, "Transfer-Encoding") {
            if size != null or chunked or not modern or not same(value, "chunked") {
                return #HttpError("unsupported or conflicting transfer encoding")
            }
            chunked = true
        } else if same(key, "Host") and request_side {
            if host { return #HttpError("duplicate Host") }
            let _ = address_for(value, false)?
            host = true
        } else if same(key, "Upgrade") or (request_side and same(key, "Expect")) {
            return #HttpError("upgrade and expectation handshakes are unsupported")
        }
        fields.push((key, value))
    }
    if request_side and modern and not host { return #HttpError("missing Host") }
    #Ok(Head { fields: fields, chunked: chunked, size: size })
}

// Consume exactly n body bytes without losing the next chunk's prefix.
effect fn transfer(sock: TcpStream, mut buf: Bytes, mut pos: usize, mut out: Bytes, n: usize) -> Result[()] {
    let mut remaining = n
    while remaining > 0 {
        if pos == buf.len() {
            buf = sock.read(READ_SIZE)?
            pos = 0
            if buf.len() == 0 { return #HttpError("truncated HTTP body") }
        }
        let available = buf.len() - pos
        let count = if remaining < available { remaining } else { available }
        out.append(part(buf, pos, pos + count)?)
        remaining = remaining - count
        pos = pos + count
    }
    #Ok(())
}

effect fn read_body(sock: TcpStream, mut buf: Bytes, mut pos: usize, head: Head,
                    request_side: Bool) -> Result[Bytes] {
    let mut out = Bytes.new()
    if head.chunked {
        let mut budget: usize = 65536
        while true {
            let row = line(sock, mut buf, mut pos, mut budget)?
            let semi = find(row, 0, 59)
            if not valid_value(row) { return #HttpError("invalid chunk extension") }
            let n = number(part(row, 0, semi)?, 16, MAX_BODY - out.len())?
            if n == 0 { break }
            transfer(sock, mut buf, mut pos, mut out, n)?
            let suffix = line(sock, mut buf, mut pos, mut budget)?
            if suffix.len() != 0 { return #HttpError("missing chunk terminator") }
        }
        // Validate trailers but never merge them into routing or framing fields.
        while true {
            let trailer = line(sock, mut buf, mut pos, mut budget)?
            if trailer.len() == 0 { break }
            let (key, _) = match parse_field(trailer) {
                #Ok(field) => field
                #HttpError(e) => { return #HttpError("invalid trailer: {e}") }
            }
            if same(key, "Content-Length") or same(key, "Transfer-Encoding") or same(key, "Host") {
                return #HttpError("invalid trailer")
            }
        }
    } else {
        let size = head.size
        if size != null {
            if size > MAX_BODY { return #HttpError("body too large") }
            transfer(sock, mut buf, mut pos, mut out, size)?
        } else if not request_side {
            // Only a response may use EOF as its body delimiter.
            out.append(part(buf, pos, buf.len())?)
            while true {
                let piece = sock.read(READ_SIZE)?
                if piece.len() == 0 { break }
                if piece.len() > MAX_BODY - out.len() { return #HttpError("body too large") }
                out.append(piece)
            }
        }
    }
    #Ok(out)
}

fn modern_version(version: Str) -> Check[Bool] {
    if version == "HTTP/1.1" { return #Ok(true) }
    if version == "HTTP/1.0" { return #Ok(false) }
    #HttpError("expected HTTP/1.0 or HTTP/1.1")
}

fn valid_method(method: Str) -> Bool {
    token(method) and method != "CONNECT"
}

/// Read a single request on an accepted stream. Set the socket timeout first.
/// The caller owns the connection and should close it after responding.
pub effect fn read_request(sock: TcpStream) -> Result[Request] {
    let mut buf = Bytes.new()
    let mut pos: usize = 0
    let mut budget = MAX_HEAD
    let row = line(sock, mut buf, mut pos, mut budget)?
    let first = find(row, 0, 32)
    if first == row.len() { return #HttpError("invalid request line") }
    let second = find(row, first + 1, 32)
    if second == row.len() { return #HttpError("invalid request line") }
    let method = text(part(row, 0, first)?)?
    let path = part(row, first + 1, second)?
    if not valid_method(method) or not valid_target(path) {
        return #HttpError("invalid method or target")
    }
    let modern = modern_version(text(part(row, second + 1, row.len())?)?)?
    let head = read_fields(sock, mut buf, mut pos, mut budget, true, modern)?
    let body = read_body(sock, mut buf, mut pos, head, true)?
    #Ok(Request { method: method, target: text(path)?, headers: head.fields, body: body })
}

/// Read one final response, skipping interim replies. Pass the original method
/// so HEAD responses never wait for the advertised representation length.
pub effect fn read_response(sock: TcpStream, method: Str) -> Result[Response] {
    let mut buf = Bytes.new()
    let mut pos: usize = 0
    let mut budget = MAX_HEAD
    while true {
        let row = line(sock, mut buf, mut pos, mut budget)?
        if row.len() < 12 or row[8] != 32 or (row.len() > 12 and row[12] != 32) or not valid_value(row) {
            return #HttpError("invalid status line")
        }
        let modern = modern_version(text(part(row, 0, 8)?)?)?
        let code = number(part(row, 9, 12)?, 10, 599)?
        if code < 100 or code == 101 { return #HttpError("unsupported status") }
        let head = read_fields(sock, mut buf, mut pos, mut budget, false, modern)?
        if (code < 200 or code == 204) and (head.chunked or head.size != null) {
            return #HttpError("body framing forbidden for this status")
        }
        if code >= 200 {
            let mut body = Bytes.new()
            if method != "HEAD" and code != 204 and code != 304 {
                body = read_body(sock, mut buf, mut pos, head, false)?
            }
            return #Ok(Response { status: code.trunc_to_int(), headers: head.fields, body: body })
        }
    }
    #HttpError("no final response")
}

// Framing, connection management and routing fields belong to the transport.
// Reject ambiguous or injectable input before connecting or writing any bytes.
fn outgoing(start: Str, fields: Headers, length: usize?, reserved: usize) -> Check[Bytes] {
    if fields.len() + reserved > MAX_FIELDS { return #HttpError("too many headers") }
    let mut out = Bytes.from(start)
    for (name, value) in fields {
        if name.len() > MAX_HEAD or value.len() > MAX_HEAD or not token(name) or not valid_value(Bytes.from(value)) {
            return #HttpError("invalid header")
        }
        let framing = same(name, "Content-Length") or same(name, "Transfer-Encoding") or same(name, "Trailer")
        let control = same(name, "Connection") or same(name, "Upgrade") or same(name, "Expect")
        if framing or control or same(name, "Host") {
            return #HttpError("reserved header: {name}")
        }
        out.append(Bytes.from("{name}: {value}\r\n"))
        if out.len() > MAX_HEAD { return #HttpError("headers too large") }
    }
    if length != null { out.append(Bytes.from("Content-Length: {length}\r\n")) }
    out.append(b"Connection: close\r\n\r\n")
    if out.len() > MAX_HEAD { return #HttpError("headers too large") }
    #Ok(out)
}

effect fn exchange(sock: TcpStream, method: Str, head: Bytes, body: Bytes, timeout_ms: u64) -> Result[Response] {
    sock.set_read_timeout(timeout_ms)?
    sock.write(head)?
    if body.len() > 0 { sock.write(body)? }
    read_response(sock, method)
}

/// Send one HTTP request. The positive timeout applies to each socket read,
/// including TLS negotiation. DNS and TCP setup use system defaults.
pub effect fn request_timeout(method: Str, url: Str, fields: Headers, body: Bytes, timeout_ms: u64) -> Result[Response] {
    send_request(method, url, fields, body, timeout_ms, Bytes.new())
}

/// Verify HTTPS against only the supplied PEM CA bundle, with a five-second I/O timeout.
pub effect fn request_with_ca(method: Str, url: Str, fields: Headers, body: Bytes, ca: Bytes) -> Result[Response] {
    if ca.len() == 0 { return #HttpError("expected a PEM CA bundle") }
    send_request(method, url, fields, body, 5000, ca)
}

effect fn send_request(method: Str, url: Str, fields: Headers, body: Bytes, timeout_ms: u64, ca: Bytes) -> Result[Response] {
    if method.len() > MAX_HEAD or not valid_method(method) { return #HttpError("invalid method") }
    if timeout_ms == 0 { return #HttpError("expected a positive read timeout") }
    if body.len() > MAX_BODY { return #HttpError("body too large") }
    let endpoint = parse_url(url)?
    let start = "{method} {endpoint.target} HTTP/1.1\r\nHost: {endpoint.authority}\r\n"
    let mut length: usize? = body.len()
    if body.len() == 0 and (method == "GET" or method == "HEAD" or method == "DELETE" or method == "OPTIONS") {
        length = null
    }
    let reserved: usize = if length == null { 2 } else { 3 }
    let head = outgoing(start, fields, length, reserved)?
    let sock = if endpoint.secure {
        std::__os::net_tls_connect(endpoint.address, timeout_ms, ca)?
    } else {
        if ca.len() > 0 { return #HttpError("a custom CA requires https://") }
        net.connect(endpoint.address)?
    }
    let result = exchange(sock, method, head, body, timeout_ms)
    let _ = sock.close()
    result
}

/// Send a request with a five-second timeout per read. Supply an absolute HTTP or HTTPS URL.
pub effect fn request(method: Str, url: Str, fields: Headers, body: Bytes) -> Result[Response] {
    request_timeout(method, url, fields, body, 5000)
}

/// Fetch an HTTP or HTTPS URL without following redirects.
pub effect fn get(url: Str) -> Result[Response] {
    request("GET", url, headers(), Bytes.new())
}

/// Fetch response headers without reading a body, even when Content-Length is present.
pub effect fn head(url: Str) -> Result[Response] {
    request("HEAD", url, headers(), Bytes.new())
}

/// Query the communication options for a resource. Inspect the Allow header when present.
pub effect fn options(url: Str) -> Result[Response] {
    request("OPTIONS", url, headers(), Bytes.new())
}

/// Request deletion of a resource without sending a body.
pub effect fn delete(url: Str) -> Result[Response] {
    request("DELETE", url, headers(), Bytes.new())
}

effect fn send_body(method: Str, url: Str, content_type: Str, body: Bytes) -> Result[Response] {
    let mut fields = headers()
    fields.push(("Content-Type", content_type))
    request(method, url, fields, body)
}

/// Post a binary body with the supplied Content-Type.
pub effect fn post(url: Str, content_type: Str, body: Bytes) -> Result[Response] {
    send_body("POST", url, content_type, body)
}

/// Create or replace a resource with the supplied representation.
pub effect fn put(url: Str, content_type: Str, body: Bytes) -> Result[Response] {
    send_body("PUT", url, content_type, body)
}

/// Apply a partial update using the server's supported patch media type.
pub effect fn patch(url: Str, content_type: Str, body: Bytes) -> Result[Response] {
    send_body("PATCH", url, content_type, body)
}

/// Accept one HTTPS connection with a leaf-first PEM certificate chain and
/// an unencrypted PEM key. TLS reads and writes default to five seconds each.
pub effect fn accept_tls(listener: TcpListener, chain: Bytes, key: Bytes) -> Result[TcpStream] {
    std::__os::net_tls_accept(listener, chain, key)
}

/// Send a final response. For HEAD supply the normal body to compute the
/// length. No body bytes are sent. Close the stream after this call.
pub effect fn respond(sock: TcpStream, req: Request, status: Int, fields: Headers, body: Bytes) -> Result[()] {
    if status < 200 or status > 599 { return #HttpError("invalid final status") }
    if body.len() > MAX_BODY { return #HttpError("body too large") }
    if (status == 204 or status == 205 or status == 304) and body.len() > 0 {
        return #HttpError("status forbids a body")
    }
    let mut length: usize? = body.len()
    if status == 204 or status == 304 { length = null }
    let head = outgoing("HTTP/1.1 {status} \r\n", fields, length, 2)?
    sock.write(head)?
    if req.method != "HEAD" and body.len() > 0 { sock.write(body)? }
    #Ok(())
}
