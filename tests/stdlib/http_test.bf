use std::{http, net, str, testing}

fn test_http_literal_hosts_and_escapes() {
    for addr in ["::", "::1", "2001:db8::", "::ffff:192.0.2.1", "1:2:3:4:5:6:7:8"] {
        testing.assert(net.is_ipv6(addr))?
        let url = http.parse_url("http://[{addr}]:81/a%20b?v=%Af")?
        testing.assert_eq(url.address, "[{addr}]:81")?
    }
    for addr in [":", ":::", "a:b", "a::b::c", "10000::", "1:2:3:4:5:6:7:8::",
                 "::ffff:1.2.3.256", "::ffff:01.2.3.4", "::ffff:1.2.3."] {
        if let #Ok(_) = http.parse_url("http://[{addr}]/") { return testing.fail("bad IPv6") }
    }
    for path in ["/%", "/%a", "/%xy", "/?x=%fg"] {
        if let #Ok(_) = http.parse_url("http://host{path}") { return testing.fail("bad escape") }
    }
    #Ok(())
}

fn test_http_urls_and_headers() {
    let v = http.parse_url("http://[::1]:8080?x=3#frag")?
    testing.assert_eq(v.authority, "[::1]:8080")?
    testing.assert_eq(v.target, "/?x=3")?
    let root = http.parse_url("HTTP://localhost")?
    testing.assert_eq(root.secure, false)?
    let secure = http.parse_url("HtTpS://[::1]?x=3#frag")?
    testing.assert_eq(secure.secure, true)?
    testing.assert_eq(secure.address, "[::1]:443")?
    testing.assert_eq(secure.target, "/?x=3")?
    let custom = http.parse_url("https://localhost:8443/")?
    testing.assert_eq(custom.address, "localhost:8443")?
    testing.assert_eq(root.address, "localhost:80")?
    testing.assert_eq(root.target, "/")?
    let mut fields = http.headers()
    fields.push(("x-Note", "first"))
    fields.push(("X-Note", "second"))
    testing.assert_eq(http.header(fields, "X-NOTE") ?? "", "first")?
    testing.assert_eq(http.header(fields, "absent"), null)?
    for url in ["https://", "https://bad:0", "https://u@h", "http://", "http://u@h", "http://host:0", "http://host:65536", "http://x/a b", "http://x/\r\nbad"] {
        if let #Ok(_) = http.parse_url(url) { return testing.fail("accepted invalid URL") }
    }
    #Ok(())
}

fn test_http_literal_url_delimiters() {
    for (url, target) in [
        ("https://[::1]:81?next=/a?b#🙂", "/?next=/a?b"),
        ("http://host?#x", "/?"),
        ("http://host//a/%23?x=%2F&y=:#ignored", "//a/%23?x=%2F&y=:"),
        ("http://host#/?", "/")
    ] {
        let endpoint = http.parse_url(url)?
        testing.assert_eq(endpoint.target, target)?
    }
    for url in ["http://[::1]x", "http://[::1]:", "http://[::1", "http://a:",
                "http://a:1:2", "http://a:+80", "http://é/", "http://h/🙂", "http://h/%K0"] {
        if let #Ok(_) = http.parse_url(url) { return testing.fail("accepted {url}") }
    }
    #Ok(())
}

effect fn test_http_post_exchange() {
    let listener = net.bind("127.0.0.1:0")?
    let addr = listener.local_addr()?
    let client = spawn {
        let reply = http.post("http://{addr}/data?q=1", "application/octet-stream", b"\x00\xFFabc")?
        testing.assert_eq(reply.status, 201)?
        testing.assert_eq(reply.body, b"done")?
        testing.assert_eq(http.header(reply.headers, "x-test") ?? "", "yes")?
        #Ok(())
    }
    let peer = listener.accept()?
    peer.set_read_timeout(2000)?
    let req = http.read_request(peer)?
    testing.assert_eq(req.method, "POST")?
    testing.assert_eq(req.target, "/data?q=1")?
    testing.assert_eq(req.body, b"\x00\xFFabc")?
    testing.assert_eq(http.header(req.headers, "host") ?? "", addr)?
    testing.assert_eq(http.header(req.headers, "content-length") ?? "", "5")?
    let mut fields = http.headers()
    fields.push(("X-Test", "yes"))
    http.respond(peer, req, 201, fields, b"done")?
    peer.close()?
    listener.close()?
    client.join()?
    #Ok(())
}

effect fn test_http_method_helpers() {
    for method in ["HEAD", "OPTIONS", "PUT", "PATCH", "DELETE"] {
        let listener = net.bind("127.0.0.1:0")?
        let addr = listener.local_addr()?
        let client = spawn {
            let url = "http://{addr}/item"
            let reply = match method {
                "HEAD" => http.head(url)?
                "OPTIONS" => http.options(url)?
                "PUT" => http.put(url, "application/octet-stream", b"\x00\xFF")?
                "PATCH" => http.patch(url, "text/plain", b"delta")?
                _ => http.delete(url)?
            }
            testing.assert_eq(reply.status, 200)?
            testing.assert_eq(http.header(reply.headers, "Content-Length") ?? "", "4")?
            if method == "HEAD" {
                testing.assert_eq(reply.body.len(), 0)?
            } else {
                testing.assert_eq(reply.body, b"done")?
            }
            testing.assert_eq(http.header(reply.headers, "Allow") ?? "", "GET, PUT")?
            #Ok(())
        }
        let peer = listener.accept()?
        peer.set_read_timeout(2000)?
        let req = http.read_request(peer)?
        testing.assert_eq(req.method, method)?
        testing.assert_eq(req.target, "/item")?
        let mime = http.header(req.headers, "content-type") ?? ""
        if method == "PUT" {
            testing.assert_eq(mime, "application/octet-stream")?
            testing.assert_eq(req.body, b"\x00\xFF")?
        } else if method == "PATCH" {
            testing.assert_eq(mime, "text/plain")?
            testing.assert_eq(req.body, b"delta")?
        } else {
            testing.assert_eq(req.body.len(), 0)?
            testing.assert_eq(http.header(req.headers, "Content-Length"), null)?
        }
        let mut fields = http.headers()
        fields.push(("Allow", "GET, PUT"))
        http.respond(peer, req, 200, fields, b"done")?
        // The client must finish without waiting for EOF, even for HEAD.
        client.join()?
        peer.close()?
        listener.close()?
    }
    #Ok(())
}

// Send raw bytes to an accepted peer so neither parser relies on our writer.
effect fn feed(data: Array[u8]) {
    let listener = net.bind("127.0.0.1:0")?
    let sender = net.connect(listener.local_addr()?)?
    let receiver = listener.accept()?
    listener.close()?
    receiver.set_read_timeout(1500)?
    sender.write(data)?
    sender.close()?
    #Ok(receiver)
}

effect fn test_http_text_boundaries() {
    let value = "\u{a0}日:🙂\u{2003}"
    let wire = "GET /%C3%A9 HTTP/1.1\r\nHost: test\r\nNote:\t {value} \t\r\nEmpty:\t \r\n\r\n"
    let req = http.read_request(feed(wire.as_bytes())?)?
    testing.assert_eq(req.target, "/%C3%A9")?
    testing.assert_eq(http.header(req.headers, "note") ?? "", value)?
    testing.assert_eq(http.header(req.headers, "empty") ?? "absent", "")?
    // Reason phrases and payloads need not be UTF-8. Field values must be.
    let raw = feed(b"HTTP/1.1 200 \xff\r\nContent-Length: 1\r\n\r\n\xff")?
    let res = http.read_response(raw, "GET")?
    testing.assert_eq(res.body, b"\xff")?
    for data in [b"GET  / HTTP/1.1\r\nHost: test\r\n\r\n",
                 b"GET\t/ HTTP/1.1\r\nHost: test\r\n\r\n",
                 b"GET / HTTP/1.1\r\nHost: test\r\nNote: \xff\r\n\r\n",
                 b"GET / HTTP/1.1\r\nHost: test\r\nContent-Length: \xc2\xa00\r\n\r\n"] {
        let peer = feed(data)?
        if let #HttpError(_) = http.read_request(peer) { continue }
        return testing.fail("accepted malformed HTTP text")
    }
    #Ok(())
}

effect fn test_http_status_and_target_rules() {
    let peer = feed(b"OPTIONS * HTTP/1.1\r\nHost: test\r\n\r\n")?
    let req = http.read_request(peer)?
    testing.assert_eq(req.target, "*")?
    let bad = feed(b"GET * HTTP/1.1\r\nHost: test\r\n\r\n")?
    if let #Ok(_) = http.read_request(bad) { return testing.fail("GET * accepted") }
    let cache = feed(b"HTTP/1.1 304 Not Modified\r\nContent-Length: 8388609\r\n\r\n")?
    let res = http.read_response(cache, "GET")?
    testing.assert_eq(res.body.len(), 0)?
    let empty = feed(b"HTTP/1.1 205 Reset\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n")?
    let valid = http.read_response(empty, "GET")?
    testing.assert_eq(valid.body.len(), 0)?
    // Keep the connection open. No missing payload should cause a timeout.
    let listener = net.bind("127.0.0.1:0")?
    let sender = net.connect(listener.local_addr()?)?
    let reset = listener.accept()?
    reset.set_read_timeout(500)?
    sender.write(b"HTTP/1.1 205 Reset\r\nContent-Length: 1\r\n\r\n")?
    if let #HttpError(_) = http.read_response(reset, "GET") { return #Ok(()) }
    testing.fail("waited for forbidden content in 205")
}

effect fn test_http_generated_field_count() {
    let listener = net.bind("127.0.0.1:0")?
    let client = net.connect(listener.local_addr()?)?
    let server = listener.accept()?
    client.set_read_timeout(1000)?
    client.write(b"GET / HTTP/1.1\r\nHost: test\r\n\r\n")?
    let req = http.read_request(server)?
    let mut fields = http.headers()
    for i in 0..99 { fields.push(("X-Value", "{i}")) }
    // A 200 adds both Connection and Content-Length. A 204 only adds
    // Connection. Rejection must leave the stream untouched for the 204.
    if let #HttpError(_) = http.respond(server, req, 200, fields, b"") {
        http.respond(server, req, 204, fields, b"")?
    } else { return testing.fail("sent too many headers") }
    let res = http.read_response(client, "GET")?
    testing.assert_eq(res.status, 204)?
    testing.assert_eq(res.headers.len(), 100)?
    #Ok(())
}

effect fn test_http_chunk_extensions() {
    let prefix = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"
    let valid = feed((prefix + "1 ; a = \"x;\\\"y\";flag\r\nx\r\n0\r\n\r\n").as_bytes())?
    let res = http.read_response(valid, "GET")?
    testing.assert_eq(res.body, b"x")?
    for suffix in ["1;", "1;=x", "1;a=", "1;a=\"x", "1;a=\"x\"y", "1;bad name", "1;a=\\"] {
        let bad = feed((prefix + suffix + "\r\nx\r\n0\r\n\r\n").as_bytes())?
        if let #HttpError(_) = http.read_response(bad, "GET") { continue }
        return testing.fail("accepted malformed chunk extension")
    }
    let trailer = feed((prefix + "0\r\nConnection: close\r\n\r\n").as_bytes())?
    if let #HttpError(_) = http.read_response(trailer, "GET") { return #Ok(()) }
    testing.fail("accepted forbidden trailer")
}

effect fn test_http_metadata_budgets() {
    let start = "HTTP/1.1 103 Early Hints\r\n\r\nHTTP/1.1 204 Empty\r\nX: "
    let exact = start + str.repeat("a", 32768 - start.byte_len() - 4)
    let peer = feed((exact + "\r\n\r\n").as_bytes())?
    let reply = http.read_response(peer, "GET")?
    testing.assert_eq(reply.status, 204)?
    let over = feed((exact + "x\r\n\r\n").as_bytes())?
    if let #HttpError(_) = http.read_response(over, "GET") { return #Ok(()) }
    testing.fail("interim response reset header budget")
}

effect fn test_http_response_framing() {
    let stream = feed(b"HTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\nHTTP/1.1 404 Not Found\r\ntRaNsFeR-encoding: CHUNKED\r\n\r\n3;x=a\r\nabc\r\n2\r\n\x00\xFE\r\n0\r\nX-Note: hi\r\n\r\n")?
    let res = http.read_response(stream, "GET")?
    testing.assert_eq(res.status, 404)?
    testing.assert_eq(res.body, b"abc\x00\xFE")?
    testing.assert_eq(http.header(res.headers, "X-Note"), null)?
    let old = feed(b"HTTP/1.0 200 OK\r\n\r\nclose framed")?
    let old_res = http.read_response(old, "GET")?
    testing.assert_eq(http.text(old_res.body)?, "close framed")?
    let h = feed(b"HTTP/1.1 200 OK\r\nContent-Length: 88\r\n\r\n")?
    let head = http.read_response(h, "HEAD")?
    testing.assert_eq(head.body.len(), 0)?
    let empty = feed(b"HTTP/1.1 204 No Content\r\n\r\n")?
    let nothing = http.read_response(empty, "GET")?
    testing.assert_eq(nothing.body.len(), 0)?
    #Ok(())
}

effect fn test_http_invalid_framing() {
    for data in [b"HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\nshort",
                 b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\ncontent-length: 1\r\n\r\nxy",
                 b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
                 b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nZ\r\n",
                 b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx!\r\n0\r\n\r\n",
                 b"HTTP/1.1 200 OK\r\nContent-Length: 18446744073709551616\r\n\r\n",
                 b"HTTP/1.1 200 OK\r\nContent-Length: 8388609\r\n\r\n",
                 b"HTTP/1.1 200 OK\n\n"] {
        let peer = feed(data)?
        if let #HttpError(_) = http.read_response(peer, "GET") { continue }
        return testing.fail("expected HTTP framing error")
    }
    #Ok(())
}

effect fn test_http_request_framing() {
    let peer = feed(b"PUT /abc HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n0\r\n\r\n")?
    let req = http.read_request(peer)?
    testing.assert_eq(req.body, b"ab")?
    for data in [b"GET / HTTP/1.1\r\n\r\n",
                 b"GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n",
                 b"GET / HTTP/1.1\r\nHost : x\r\n\r\n",
                 b"GET / HTTP/1.1\r\nHost: x\r\n bad\r\n\r\n"] {
        let bad = feed(data)?
        if let #HttpError(_) = http.read_request(bad) { continue }
        return testing.fail("expected invalid request")
    }
    #Ok(())
}

effect fn test_http_rejects_bad_outgoing_headers() {
    for (name, value) in [("A", "line\r\nInjected: v"), ("bad key", "ok"), ("hoSt", "other"), ("Content-Length", "42"), ("transfer-encoding", "chunked")] {
        let mut fields = http.headers()
        fields.push((name, value))
        if let #HttpError(_) = http.request("GET", "http://127.0.0.1:1/", fields, b"") { continue }
        return testing.fail("invalid header reached the network")
    }
    #Ok(())
}

effect fn test_http_split_reads_and_large_binary() {
    let listener = net.bind("127.0.0.1:0")?
    let addr = listener.local_addr()?
    let client = spawn {
        let reply = http.get("http://{addr}/large")?
        testing.assert_eq(reply.status, 200)?
        testing.assert_eq(reply.body.len(), 262144)?
        for i in 0..reply.body.len() {
            if reply.body[i] != i.trunc_to_u8() { return testing.fail("corrupted byte") }
        }
        #Ok(())
    }
    let peer = listener.accept()?
    peer.set_read_timeout(2000)?
    let req = http.read_request(peer)?
    testing.assert_eq(req.method, "GET")?
    testing.assert_eq(req.body.len(), 0)?
    let mut block = Buffer.with_capacity(4096)
    for i in 0..4096 { block.push(i.trunc_to_u8()) }
    let block_arr = block.to_array()
    peer.write(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r")?
    peer.write(b"\n\r\n")?
    for i in 0..64 {
        peer.write(b"1000\r\n")?
        peer.write(block_arr)?
        peer.write(b"\r\n")?
    }
    peer.write(b"0\r\n\r\n")?
    // A framed response must finish without waiting for TCP EOF.
    client.join()?
    peer.close()?
    listener.close()?
    #Ok(())
}

// A 1-byte chunk costs five framing bytes. The two-digit final zero
// consumes the last six. A third digit exceeds the budget by one.
effect fn test_http_chunk_budget() {
    let prefix = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"
    let chunks = prefix + str.repeat("1\r\nx\r\n", 13106)
    for ending in ["00", "000"] {
        let listener = net.bind("127.0.0.1:0")?
        let addr = listener.local_addr()?
        let sender = spawn {
            let socket = net.connect(addr)?
            socket.write((chunks + ending + "\r\n\r\n").as_bytes())?
            socket.close()
        }
        let peer = listener.accept()?
        peer.set_read_timeout(5000)?
        let response = http.read_response(peer, "GET")
        sender.join()?
        peer.close()?
        listener.close()?
        match response {
            #Ok(reply) if ending == "00" => testing.assert_eq(reply.body.len(), 13106)?
            #HttpError(_) if ending == "000" => ()
            _ => { return testing.fail("wrong chunk metadata limit") }
        }
    }
    #Ok(())
}

effect fn test_http_max_binary_body() {
    let listener = net.bind("127.0.0.1:0")?
    let addr = listener.local_addr()?
    let payload = str.repeat("01234567", 1048576).as_bytes()
    let client = spawn {
        let reply = http.put("http://{addr}/", "application/octet-stream", payload)?
        testing.assert_eq(reply.body, payload)?
        #Ok(())
    }
    let peer = listener.accept()?
    peer.set_read_timeout(5000)?
    let req = http.read_request(peer)?
    testing.assert_eq(req.body, payload)?
    http.respond(peer, req, 200, http.headers(), req.body)?
    peer.close()?
    client.join()?
    listener.close()?
    #Ok(())
}

effect fn test_http_limits_and_timeout() {
    let listener = net.bind("127.0.0.1:0")?
    let sender = net.connect(listener.local_addr()?)?
    let peer = listener.accept()?
    peer.set_read_timeout(30)?
    sender.write(b"GET / HTTP/1.1\r\nHost: test\r\n")?
    if let #Timeout = http.read_request(peer) {
        peer.close()?
    } else { return testing.fail("expected timeout on incomplete headers") }
    sender.close()?
    listener.close()?
    let mut data = Buffer.from_str("GET / HTTP/1.1\r\nHost: x\r\n")
    for i in 0..100 { data.extend_from_array(b"X: 1\r\n") }
    data.extend_from_array(b"\r\n")
    let overflow = feed(data.to_array())?
    if let #HttpError(_) = http.read_request(overflow) { return #Ok(()) }
    testing.fail("accepted too many headers")
}
