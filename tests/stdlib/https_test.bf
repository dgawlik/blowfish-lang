use std::{fs, http, net, testing}

// The fixture CA signs only this test certificate for 127.0.0.1. Its
// signing key was discarded. Never use the fixture server key elsewhere.
effect fn test_https_binary_exchange() {
    let ca = fs.read_bytes("tests/fixtures/https/ca.pem")?
    let chain = fs.read_bytes("tests/fixtures/https/server.pem")?
    let key = fs.read_bytes("tests/fixtures/https/test-only-key.pem")?
    let listener = net.bind("127.0.0.1:0")?
    let addr = listener.local_addr()?
    let client = spawn {
        let reply = http.request_with_ca("PATCH", "https://{addr}/data?q=1#private", http.headers(), b"\x00\xFF", ca)?
        testing.assert_eq(reply.status, 201)?
        testing.assert_eq(reply.body, b"done")?
        #Ok(())
    }
    let peer = http.accept_tls(listener, chain, key)?
    peer.set_read_timeout(2000)?
    testing.assert_eq(peer.local_addr()?, addr)?
    let req = http.read_request(peer)?
    testing.assert_eq(req.method, "PATCH")?
    testing.assert_eq(req.target, "/data?q=1")?
    testing.assert_eq(req.body, b"\x00\xFF")?
    testing.assert_eq(http.header(req.headers, "Host") ?? "", addr)?
    http.respond(peer, req, 201, http.headers(), b"done")?
    peer.close()?
    client.join()?
    listener.close()?
    #Ok(())
}

effect fn test_https_rejects_untrusted_server() {
    let chain = fs.read_bytes("tests/fixtures/https/server.pem")?
    let key = fs.read_bytes("tests/fixtures/https/test-only-key.pem")?
    let listener = net.bind("127.0.0.1:0")?
    let addr = listener.local_addr()?
    let client = spawn {
        if let #IoError(_) = http.get("https://{addr}/") {
            #Ok(())
        } else { testing.fail("accepted untrusted server") }
    }
    if let #Ok(_) = http.accept_tls(listener, chain, key) {
        return testing.fail("expected handshake failure")
    }
    client.join()?
    listener.close()?
    #Ok(())
}

effect fn test_https_handshake_timeout() {
    let listener = net.bind("127.0.0.1:0")?
    let addr = listener.local_addr()?
    if let #Timeout = http.request_timeout("GET", "https://{addr}/", http.headers(), Bytes.new(), 50) {
        listener.close()?
        #Ok(())
    } else { testing.fail("expected TLS handshake timeout") }
}

effect fn test_https_requires_explicit_trust() -> [#Ok(()) | #Fail(Str) | #IoError(Str) | #Closed] {
    let url = "https://127.0.0.1:1/"
    if let #HttpError(_) = http.request_with_ca("GET", url, http.headers(), Bytes.new(), Bytes.new()) {
    } else { return testing.fail("accepted empty CA bundle") }
    if let #HttpError(_) = http.request_with_ca("GET", "http://127.0.0.1:1/", http.headers(), Bytes.new(), b"ca") {
    } else { return testing.fail("accepted plaintext with custom CA") }
    let listener = net.bind("127.0.0.1:0")?
    if let #IoError(_) = http.accept_tls(listener, b"invalid", b"invalid") {
        listener.close()?
        #Ok(())
    } else { testing.fail("expected invalid server identity") }
}
