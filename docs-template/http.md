# Networking, TLS and HTTP

`std::net` provides TCP, UDP, DNS, and TLS 1.2/1.3 streams, and `std::http` builds a pure-Blowfish HTTP/1.1 & HTTPS client and server directly on top — shipping inside the compiler with zero external packages.

## Local HTTP Service and Client (`std::http` + `std::net`)

The server binds `127.0.0.1:0` so the OS chooses an ephemeral port. A worker thread performs `http.get` while the main thread accepts, decodes the request, encodes a typed JSON payload, and responds.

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
        let body = (json.try_encode(reading)?).as_bytes()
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

## Client Verbs, Headers, URL Parsing and Timeouts

| Call | Purpose |
| --- | --- |
| `http.get(url)` / `head` / `options` / `delete` | Bodyless HTTP/HTTPS requests |
| `http.post(url, content_type, body)` / `put` / `patch` | Requests carrying an `Array[u8]` body and `Content-Type` |
| `http.request(method, url, fields, body)` | Custom method and ordered `Headers` (`Vec[(Str, Str)]`) |
| `http.request_timeout(method, url, fields, body, ms)` | Explicit per-read timeout in milliseconds (default `5000` ms) |
| `http.request_with_ca(method, url, fields, body, ca_pem)` | HTTPS with a private PEM trust bundle replacing bundled public roots |
| `http.parse_url(url)` / `http.header(fields, name)` / `http.text(body)` | Pure helpers for URL decomposition, case-insensitive header lookup, and UTF-8 body decoding |

- **HTTPS verification:** `https://` URLs negotiate HTTP/1.1 over TLS 1.2 or 1.3 using bundled `webpki-roots` (or your custom PEM bundle via `request_with_ca`) and verify the certificate chain, expiry, and hostname/IP. Clients never downgrade to plaintext and do not follow redirects automatically.
- **Serving HTTPS:** Replace `listener.accept()` with `http.accept_tls(listener, chain_pem, key_pem)` (or `net.accept_tls` / `net.connect_tls` for raw TLS streams).
- **Limits & auditing:** Maximum buffered body is 8 MiB; start line + headers share a 32 KiB limit (max 100 headers); chunk framing/trailers have a 64 KiB budget. All network calls carry effect `net`, and `bf audit` lists literal client destinations under `net` capabilities.

## URL Parsing and UDP Loopback Example

```blowfish net_udp.bf
use std::{http, io, net}

effect fn main() {
    let url = http.parse_url("https://api.example.org:8443/v1/readings?city=Oslo")?
    io.println("secure={url.secure} addr={url.address} target={url.target} ipv6={net.is_ipv6("::1")}")

    let rx = net.udp_bind("127.0.0.1:0")?
    let tx = net.udp_bind("127.0.0.1:0")?
    let dest = rx.local_addr()?
    rx.set_read_timeout(2000)?
    let sent = tx.send_to(dest, b"ping")?
    let got = rx.recv_from(64)?
    tx.close()?
    rx.close()?

    io.println("udp sent={sent} got={Str.from_utf8(got)?}")
    #Ok(())
}
```

```text output
secure=true addr=api.example.org:8443 target=/v1/readings?city=Oslo ipv6=true
udp sent=4 got=ping
```
