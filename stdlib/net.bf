//! TCP, TLS, UDP, and DNS networking.
use std::ascii::{find_byte, parse_uint}

fn ipv4_tail(data: Bytes, start: usize) -> Bool {
    let mut pos = start
    for i in 0..4 {
        let end = data.find_byte(pos, 46)
        if (i == 3) != (end == data.len()) or pos == end { return false }
        if end - pos > 1 and data[pos] == 48 { return false }
        if let #Ok(octet) = data.slice(pos..end) {
            if octet.parse_uint(10, 255) == null { return false }
        } else { return false }
        pos = end + 1
    }
    true
}

/// Validate a bare IPv6 literal, including compressed and IPv4-mapped
/// addresses. Brackets, zone identifiers and ports are not part of it.
pub fn is_ipv6(address: Str) -> Bool {
    let data = Bytes.from(address)
    let n = data.len()
    if n < 2 { return false }
    let mut compressed = data[0] == 58
    if compressed and data[1] != 58 { return false }
    let mut pos: usize = if compressed { 2 } else { 0 }
    let mut groups = 0
    while pos < n {
        let end = data.find_byte(pos, 58)
        if end == pos { return false }
        if end == n and data.find_byte(pos, 46) < n {
            if not data.ipv4_tail(pos) { return false }
            groups = groups + 2
            break
        }
        if end - pos > 4 { return false }
        if let #Ok(group) = data.slice(pos..end) {
            if group.parse_uint(16, 65535) == null { return false }
        } else { return false }
        groups = groups + 1
        if end == n { break }
        pos = end + 1
        if pos == n { return false }
        if data[pos] == 58 {
            if compressed { return false }
            compressed = true
            pos = pos + 1
        }
    }
    // A single :: must stand for at least one of the eight groups.
    if compressed { groups < 8 } else { groups == 8 }
}

/// Resolve a hostname or `host:port` into socket address strings.
pub effect fn dns(host: Str) -> [#Ok(Vec[Str]) | #IoError(Str)] {
    std::__os::net_dns(host)
}

/// Resolve a hostname or `host:port` into socket address strings.
pub effect fn resolve(host: Str) -> [#Ok(Vec[Str]) | #IoError(Str)] {
    dns(host)
}

/// Open a TCP connection to `host:port`.
pub effect fn connect(addr: Str) -> [#Ok(TcpStream) | #IoError(Str) | #Timeout] {
    std::__os::net_connect(addr)
}

/// Open a TCP connection to `host:port`.
pub effect fn tcp_connect(addr: Str) -> [#Ok(TcpStream) | #IoError(Str) | #Timeout] {
    connect(addr)
}

/// Open verified TLS to host:port with HTTP/1.1 ALPN. An empty CA bundle
/// selects the default roots. A PEM bundle replaces them for this call.
pub effect fn connect_tls(addr: Str, timeout_ms: u64, ca: Bytes) -> [#Ok(TcpStream) | #IoError(Str) | #Timeout] {
    std::__os::net_tls_connect(addr, timeout_ms, ca)
}

/// Accept TLS with HTTP/1.1 ALPN, a leaf-first PEM chain and unencrypted
/// PEM key. Handshake I/O and subsequent reads and writes default to 5 s.
pub effect fn accept_tls(listener: TcpListener, chain: Bytes, key: Bytes) -> [#Ok(TcpStream) | #IoError(Str) | #Timeout | #Closed] {
    std::__os::net_tls_accept(listener, chain, key)
}

/// Bind a TCP listener to `host:port`.
pub effect fn bind(addr: Str) -> [#Ok(TcpListener) | #IoError(Str)] {
    std::__os::net_bind(addr)
}

/// Bind a TCP listener to `host:port`.
pub effect fn tcp_bind(addr: Str) -> [#Ok(TcpListener) | #IoError(Str)] {
    bind(addr)
}

/// Bind a UDP socket to `host:port`.
pub effect fn udp_bind(addr: Str) -> [#Ok(UdpSocket) | #IoError(Str)] {
    std::__os::net_udp_bind(addr)
}

/// Send a datagram to `addr` over `sock`, returning the number of bytes written.
pub effect fn send_to(sock: UdpSocket, addr: Str, data: Bytes) -> [#Ok(usize) | #IoError(Str) | #Timeout | #Closed] {
    std::__os::net_send_to(sock, addr, data)
}
