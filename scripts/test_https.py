"""Offline HTTPS/TLS interoperability test harness for Blowfish (`bf`).

Runs a Blowfish executable against a local Python TLS server bound to loopback
(`127.0.0.1`) to verify `std.http.request_with_ca` without external network
access. Exercises:

- Repeated binary `PUT` echo exchanges alternating between TLS 1.2 and TLS 1.3
  with ALPN `http/1.1`, URL fragment stripping, `Content-Length` request bodies,
  chunked transfer-encoded responses, and clean TLS `close_notify` shutdown.
- Certificate hostname verification rejection when connecting to `localhost`
  against a certificate issued for `127.0.0.1` (confirming SNI reports
  `localhost`).
- Rejection of a truncated EOF-delimited response when the peer closes the TCP
  connection without sending a TLS `close_notify` alert.

Usage:
    python scripts/test_https.py path/to/bf

Requires the offline CA certificate, server certificate, and test-only private
key under `tests/fixtures/https/`.
"""
import http.client
from pathlib import Path
import socket
import ssl
import subprocess
import sys
import tempfile

# Repository root used as subprocess cwd and base path for test fixtures.
ROOT = Path(__file__).resolve().parents[1]
CERTS = ROOT / "tests/fixtures/https"
# Number of alternating TLS 1.2 / TLS 1.3 binary PUT exchanges to execute.
COUNT = 100
# Blowfish source template executed by the client subprocess. Placeholders
# `PORT` and `COUNT` are substituted before writing to a temporary `.bf` file.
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
    """Build a server-side SSL context pinned to a single TLS version.

    Configures ALPN to advertise only `http/1.1` and loads the offline test
    server certificate chain and private key from `CERTS`.

    Args:
        version: Exact `ssl.TLSVersion` value enforced for both minimum and
            maximum protocol version bounds.

    Returns:
        A configured `ssl.SSLContext` suitable for wrapping accepted sockets
        with `server_side=True`.
    """
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ctx.maximum_version = version
    ctx.set_alpn_protocols(["http/1.1"])
    ctx.load_cert_chain(CERTS / "server.pem", CERTS / "test-only-key.pem")
    return ctx


def exercise(listener):
    """Run the server side of all HTTPS interoperability checks.

    Accepts connections from the `bf` client subprocess in sequence:

    1. `COUNT` binary `PUT` exchanges alternating between TLS 1.2 (even
       indices) and TLS 1.3 (odd indices), validating ALPN, request target
       fragment stripping, `Content-Length`, and payload bytes before echoing
       the body back via chunked transfer encoding.
    2. One TLS 1.3 handshake targeting `localhost` to confirm the client sends
       the expected SNI name and rejects the mismatched certificate.
    3. One TLS 1.2 request answered with an EOF-delimited partial body and
       closed without TLS `close_notify`.

    Args:
        listener: Bound, listening TCP `socket.socket` accepting connections
            from the client subprocess.

    Raises:
        AssertionError: If ALPN negotiation, HTTP framing, echoed payload
            contents, TLS shutdown behavior, or SNI values do not match
            expectations, or if a mismatched certificate is accepted.
        ssl.SSLError: If an unexpected TLS error occurs during the echo loop
            or truncated-response check.
        TimeoutError: If the client does not connect or respond within the
            5-second per-socket timeout.
    """
    versions = [server(ssl.TLSVersion.TLSv1_2), server(ssl.TLSVersion.TLSv1_3)]
    payload = b"\x00\xffabcdef" * 8192
    for i in range(COUNT):
        sock, _ = listener.accept()
        sock.settimeout(5)
        # Keep suppress_ragged_eofs=False so an unclean EOF without close_notify
        # surfaces as an SSLError rather than silently reading as end-of-stream.
        with versions[i % 2].wrap_socket(
            sock, server_side=True, suppress_ragged_eofs=False
        ) as peer:
            assert peer.selected_alpn_protocol() == "http/1.1"
            with peer.makefile("rb") as stream:
                # Confirm the `#hidden` fragment was stripped while `?x=3` was preserved.
                assert stream.readline() == b"PUT /echo?x=3 HTTP/1.1\r\n"
                headers = http.client.parse_headers(stream)
                assert int(headers["Content-Length"]) == len(payload)
                assert stream.read(len(payload)) == payload
            peer.sendall(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
            # Use 8191-byte chunks (misaligned with both the 8-byte pattern and
            # typical power-of-two buffers) to exercise chunked reassembly.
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
    # Exiting the context manager without calling peer.unwrap() omits close_notify.
    sock, _ = listener.accept()
    sock.settimeout(5)
    with versions[0].wrap_socket(sock, server_side=True) as peer:
        with peer.makefile("rb") as stream:
            assert stream.readline().startswith(b"GET ")
            http.client.parse_headers(stream)
        peer.sendall(b"HTTP/1.1 200 OK\r\n\r\npartial")


def main():
    """Start the ephemeral loopback server, run the `bf` client, and verify results.

    Materializes `PROGRAM` with the dynamically assigned listener port and
    `COUNT` into a temporary directory, spawns `<sys.argv[1]> run <source>`
    with `ROOT` as its working directory so relative fixture paths resolve,
    runs `exercise(listener)`, and asserts the client exits cleanly.

    Raises:
        IndexError: If the path to the `bf` executable is omitted from
            `sys.argv`.
        AssertionError: If any server-side check fails or the client subprocess
            returns a non-zero exit code.
        subprocess.TimeoutExpired: If the client subprocess does not exit
            within 10 seconds after the server checks finish.
    """
    with tempfile.TemporaryDirectory() as tmp, socket.socket() as listener:
        # Bind to port 0 so the OS selects an available ephemeral port.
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
                # Avoid leaving the client process hanging if an assertion raises early.
                if process.poll() is None:
                    process.kill()
    print(f"{COUNT} binary TLS exchanges, hostname rejection and truncation checks passed")


if __name__ == "__main__":
    main()
