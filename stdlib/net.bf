//! TCP, UDP, and DNS networking.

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
