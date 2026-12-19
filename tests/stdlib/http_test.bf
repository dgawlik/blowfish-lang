use std::{http, net, testing}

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
effect fn feed(data: Bytes) {
    let listener = net.bind("127.0.0.1:0")?
    let sender = net.connect(listener.local_addr()?)?
    let receiver = listener.accept()?
    listener.close()?
    receiver.set_read_timeout(1500)?
    sender.write(data)?
    sender.close()?
    #Ok(receiver)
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
        if let #HttpError(_) = http.request("GET", "http://127.0.0.1:1/", fields, Bytes.new()) { continue }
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
    let mut block = Bytes.with_capacity(4096)
    for i in 0..4096 { block.push(i.trunc_to_u8()) }
    peer.write(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r")?
    peer.write(b"\n\r\n")?
    for i in 0..64 {
        peer.write(b"1000\r\n")?
        peer.write(block)?
        peer.write(b"\r\n")?
    }
    peer.write(b"0\r\n\r\n")?
    // A framed response must finish without waiting for TCP EOF.
    client.join()?
    peer.close()?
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
    let mut data = Bytes.from("GET / HTTP/1.1\r\nHost: x\r\n")
    for i in 0..100 { data.append(b"X: 1\r\n") }
    data.append(b"\r\n")
    let overflow = feed(data)?
    if let #HttpError(_) = http.read_request(overflow) { return #Ok(()) }
    testing.fail("accepted too many headers")
}
