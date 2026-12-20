# HTTP clients and servers

Use `std::http` to exchange HTTP/1.1 messages over a TCP connection. The library uses blocking I/O and handles one request per connection. It ships with the compiler and needs no additional packages.

Prefer `https://` for network requests. Every client operation chooses TLS from the URL scheme, including when you specify a custom port. The client never retries a failed TLS exchange over plaintext. It does not follow redirects or decompress content.

## Run a local weather service

Save this as `weather-http.bf` and run `bf run weather-http.bf`. The operating system chooses an available port on the loopback interface. A worker sends the request while the main thread handles it. The program exits after one exchange.

```blowfish weather-http.bf
use std::{http, io, json, net}

alias Reading = { degrees: Int, name: Str }

effect fn main() {
    let listener = net.bind("127.0.0.1:0")?
    let address = listener.local_addr()?
    let client = spawn {
        let reply = http.get("http://{address}/weather")?
        if reply.status == 200 {
            let r = json.decode_bytes[Reading](reply.body)?
            io.println("{r.name}: {r.degrees} degrees")
        } else {
            io.println("HTTP {reply.status}")
        }
        #Ok(())
    }

    let peer = listener.accept()?
    peer.set_read_timeout(2000)?
    let req = http.read_request(peer)?
    if req.method == "GET" and req.target == "/weather" {
        let reading: Reading = { degrees: 7, name: "Oslo" }
        let mut fields = http.headers()
        fields.push(("Content-Type", "application/json"))
        let body = Bytes.from(json.try_encode(reading)?)
        http.respond(peer, req, 200, fields, body)?
    } else {
        http.respond(peer, req, 404, http.headers(), b"Not found")?
    }
    peer.close()?
    listener.close()?
    client.join()?
    #Ok(())
}
```

```text output
Oslo: 7 degrees
```

Try changing the client's path to `/missing`. The server replies with `404`. A valid HTTP response is a successful exchange even if its status indicates a problem. Check `reply.status` before decoding the body.

## Make a verified HTTPS request

```blowfish excerpt
let reply = http.get("https://example.org/")?
io.println(reply.status)
```

The client offers HTTP/1.1 over TLS 1.2 or 1.3. It checks the certificate chain, validity period and DNS name or IP address against the URL. The runtime includes public CA roots from `webpki-roots`. Updating the operating system trust store does not update a compiled program. Rebuild with an updated runtime to refresh those roots.

For a private service, load a trusted PEM certificate bundle from a file you control. The supplied roots replace the public roots for just this request. The host still has to match the certificate. Plain HTTP and empty bundles are rejected.

```blowfish excerpt
use std::{fs, http}

let ca = fs.read_bytes("internal-ca.pem")?
let reply = http.request_with_ca("GET", "https://service.internal/status", http.headers(), Bytes.new(), ca)?
```

## Choose a client operation

| Call | Purpose |
| --- | --- |
| `http.get(url)` | Retrieve a resource |
| `http.head(url)` | Read the status and headers without downloading a body |
| `http.options(url)` | Ask which operations the resource supports |
| `http.post(url, content_type, body)` | Send a `Bytes` body with a media type |
| `http.put(url, content_type, body)` | Create or replace the resource with a complete representation |
| `http.patch(url, content_type, body)` | Send a partial update in a format the server accepts |
| `http.delete(url)` | Request deletion of a resource |
| `http.request(method, url, fields, body)` | Set a method and headers |
| `http.request_with_ca(method, url, fields, body, ca)` | Use private PEM trust anchors for HTTPS |
| `http.request_timeout(method, url, fields, body, ms)` | Set a positive timeout in milliseconds for each read |

Pass an absolute URL such as `http://localhost:8080/weather?city=Oslo`. HTTP defaults to port 80 and HTTPS to port 443. The parsed URL has a `secure` flag indicating HTTPS. Use brackets around an IPv6 address and percent-encode spaces and non-ASCII characters in the path or query. `http.parse_url(url)` returns the authority, connection address and request target without opening a socket. Fragments stay local.

The client returns `#Ok(response)`, `#HttpError(message)`, `#IoError(message)`, `#Closed` or `#Timeout`. The first error describes an invalid message or unsupported feature. The others come from the network. The default read timeout is five seconds. It applies separately to each read. For HTTPS the timeout also covers each handshake read and each socket write. DNS, TCP connection setup and plaintext writes use the underlying system behavior. TLS verification failures return `#IoError`. A close-delimited HTTPS response needs a clean TLS shutdown.

HEAD always returns empty body bytes. Its `Content-Length` can describe what a GET would return. For OPTIONS, use `http.header(reply.headers, "Allow")` to check the advertised methods when the server supplies them.

POST, PUT and PATCH accept a media type and a `Bytes` body. For a JSON POST, encode the value first and convert the resulting string to bytes.

```blowfish excerpt
let text = json.try_encode(reading)?
let reply = http.post(url, "application/json", Bytes.from(text))?
```

## Read headers and bodies

`http.headers()` creates an ordered list of string pairs. Add fields with `fields.push(("Accept", "application/json"))`. Use `http.header(reply.headers, "Content-Type")` to get the first match as a nullable string. Names are case-insensitive. Iterate over all pairs to access repeated fields.

The library supplies `Host`, `Content-Length` and `Connection` as appropriate. It rejects attempts to set them or to add `Transfer-Encoding`, `Trailer`, `Expect` or `Upgrade`. Keep binary bodies as `Bytes`. For UTF-8 use `http.text(reply.body)?`. For JSON use [typed decoding](codecs.md) on the bytes directly.

## Serve one request

The caller owns the listener and accepted stream. Set a read timeout on the stream, call `http.read_request(peer)`, and inspect the method and target. The target includes the query, so `/weather?city=Oslo` differs from `/weather`. Reply with `http.respond(peer, req, status, fields, body)` and close the stream. For HEAD supply the ordinary response body so the library can compute its length while omitting the bytes. For 204, 205 and 304 supply an empty body.

If you already own a client stream, `http.read_response(peer, method)` reads a final response. Pass the original method so a HEAD response finishes immediately. Both readers can buffer beyond the end of one message. Do not reuse the stream for another exchange.

## Serve HTTPS

Use `http.accept_tls` in place of `listener.accept()`. Load the leaf certificate followed by any intermediate certificates in PEM format and a matching unencrypted PEM private key. Keep the key outside source control. The helper validates the identity configuration before accepting one connection. It performs the handshake and returns a stream for the same HTTP readers and writers.

```blowfish excerpt
let chain = fs.read_bytes("chain.pem")?
let key = fs.read_bytes("key.pem")?
let listener = net.bind("127.0.0.1:8443")?
let peer = http.accept_tls(listener, chain, key)?
let req = http.read_request(peer)?
http.respond(peer, req, 200, http.headers(), b"hello")?
peer.close()?
listener.close()?
```

Accept waits for a connection. After TCP accept, each read and write has a five-second timeout by default. Call `peer.set_read_timeout(ms)` to change the read timeout after the handshake. Close the stream explicitly to send the TLS shutdown notification. The server does not request client certificates. HTTP/2 and mutual TLS are outside this API.

## Limits and capability reports

The readers accept HTTP/1.0 and HTTP/1.1, with fixed-length bodies, HTTP/1.1 chunked transfer coding, and responses delimited by connection close. The library buffers the entire body. It rejects ambiguous lengths and unsupported transfer codings. Chunk trailers are checked and discarded.

- The maximum body size is 8 MiB. The start line and headers share a 32 KiB limit with at most 100 header fields. Header values must be valid UTF-8.
- Chunk framing and trailers have a separate 64 KiB budget.
- The server accepts paths beginning with `/` and the server-wide request `OPTIONS *`. Use two hexadecimal digits after each `%` in the path or query. Protocol upgrades, CONNECT tunnels and expectation handshakes are unsupported.

For direct access to a TLS stream, use `net.connect_tls(address, timeout_ms, ca)` or `net.accept_tls(listener, chain, key)`. Both advertise HTTP/1.1. An empty CA buffer selects the default roots. A supplied PEM bundle replaces them for that connection. The `http.accept_tls` helper delegates to `net.accept_tls`.

Network calls require an `effect fn`. [Capability reports](audit.md) list client destinations under `net`. Literal URLs contribute the host and port. Computed URLs can appear as `<dynamic>`.
