"""Offline interoperability test. Run python scripts/test_https.py path/to/bf."""
import http.client
from pathlib import Path
import socket
import ssl
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
CERTS = ROOT / "tests/fixtures/https"
COUNT = 100
PROGRAM = r'''use std::{fs, http, testing}
effect fn main() {
    let ca = fs.read_bytes("tests/fixtures/https/ca.pem")?
    let url = "https://127.0.0.1:PORT/echo?x=3#hidden"
    let mut payload = Bytes.new()
    for i in 0..8192 { payload.append(b"\x00\xFFabcdef") }
    for i in 0..COUNT {
        let reply = http.request_with_ca("PUT", url, http.headers(), payload, ca)?
        testing.assert_eq(reply.status, 200)?
        testing.assert_eq(reply.body, payload)?
    }
    let wrong = "https://localhost:PORT/"
    if let #IoError(_) = http.request_with_ca("GET", wrong, http.headers(), Bytes.new(), ca) {
    } else { return testing.fail("expected hostname mismatch") }
    if let #IoError(_) = http.request_with_ca("GET", url, http.headers(), Bytes.new(), ca) {
    } else { return testing.fail("accepted truncated EOF-delimited response") }
    #Ok(())
}
'''


def server(version):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ctx.maximum_version = version
    ctx.set_alpn_protocols(["http/1.1"])
    ctx.load_cert_chain(CERTS / "server.pem", CERTS / "test-only-key.pem")
    return ctx


def exercise(listener):
    versions = [server(ssl.TLSVersion.TLSv1_2), server(ssl.TLSVersion.TLSv1_3)]
    payload = b"\x00\xffabcdef" * 8192
    for i in range(COUNT):
        sock, _ = listener.accept()
        sock.settimeout(5)
        with versions[i % 2].wrap_socket(
            sock, server_side=True, suppress_ragged_eofs=False
        ) as peer:
            assert peer.selected_alpn_protocol() == "http/1.1"
            with peer.makefile("rb") as stream:
                assert stream.readline() == b"PUT /echo?x=3 HTTP/1.1\r\n"
                headers = http.client.parse_headers(stream)
                assert int(headers["Content-Length"]) == len(payload)
                assert stream.read(len(payload)) == payload
            peer.sendall(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
            for start in range(0, len(payload), 8191):
                part = payload[start:start + 8191]
                peer.sendall(b"%x\r\n" % len(part) + part + b"\r\n")
            peer.sendall(b"0\r\n\r\n")
            # Require the client's close_notify before closing the socket.
            # Sending a reciprocal alert after TCP close can race a Windows reset.
            assert peer.recv(1) == b""

    # A trusted chain for 127.0.0.1 must fail for the DNS name localhost.
    sock, _ = listener.accept()
    sock.settimeout(5)
    names = []
    versions[1].set_servername_callback(lambda _, name, ctx: names.append(name))
    try:
        with versions[1].wrap_socket(sock, server_side=True):
            raise AssertionError("certificate name mismatch accepted")
    except ssl.SSLError:
        assert names == ["localhost"]

    # Close without TLS close_notify. A partial body must not be reported as complete.
    sock, _ = listener.accept()
    sock.settimeout(5)
    with versions[0].wrap_socket(sock, server_side=True) as peer:
        with peer.makefile("rb") as stream:
            assert stream.readline().startswith(b"GET ")
            http.client.parse_headers(stream)
        peer.sendall(b"HTTP/1.1 200 OK\r\n\r\npartial")


def main():
    with tempfile.TemporaryDirectory() as tmp, socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        listener.settimeout(15)
        source = Path(tmp) / "interop.bf"
        program = PROGRAM.replace("PORT", str(listener.getsockname()[1]))
        source.write_text(program.replace("COUNT", str(COUNT)), encoding="utf8")
        with subprocess.Popen([sys.argv[1], "run", source], cwd=ROOT) as process:
            try:
                exercise(listener)
                assert process.wait(timeout=10) == 0
            finally:
                if process.poll() is None:
                    process.kill()
    print(f"{COUNT} binary TLS exchanges, hostname rejection and truncation checks passed")


if __name__ == "__main__":
    main()
