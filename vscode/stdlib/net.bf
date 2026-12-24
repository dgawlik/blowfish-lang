//! TCP, UDP, DNS, and TLS networking.
pub opaque type TcpStream = {}
pub opaque type TcpListener = {}
pub opaque type UdpSocket = {}
/// Test whether an address string is an IPv6 literal.
pub fn is_ipv6(address: Str) -> Bool
/// Open verified TLS to host:port with HTTP/1.1 ALPN. An empty CA bundle
/// selects the default roots. A PEM bundle replaces them for this call.
pub effect fn connect_tls(addr: Str, timeout_ms: u64, ca: Array[u8]) -> [#Ok(TcpStream) | #IoError(Str) | #Timeout]
/// Accept TLS with HTTP/1.1 ALPN, a leaf-first PEM chain and unencrypted PEM key.
pub effect fn accept_tls(listener: TcpListener, chain: Array[u8], key: Array[u8]) -> [#Ok(TcpStream) | #IoError(Str) | #Timeout | #Closed]
/// Resolve a host name.
pub effect fn dns(host: Str) -> [#Ok(Array[Str]) | #IoError(Str)]
/// Resolve a host name.
pub effect fn resolve(host: Str) -> [#Ok(Array[Str]) | #IoError(Str)]
/// Connect to a TCP endpoint.
pub effect fn connect(address: Str) -> [#Ok(TcpStream) | #IoError(Str) | #Timeout]
/// Connect to a TCP endpoint.
pub effect fn tcp_connect(address: Str) -> [#Ok(TcpStream) | #IoError(Str) | #Timeout]
/// Listen for TCP connections.
pub effect fn bind(address: Str) -> [#Ok(TcpListener) | #IoError(Str)]
/// Listen for TCP connections.
pub effect fn tcp_bind(address: Str) -> [#Ok(TcpListener) | #IoError(Str)]
/// Bind a UDP socket.
pub effect fn udp_bind(address: Str) -> [#Ok(UdpSocket) | #IoError(Str)]
/// Send a datagram.
pub effect fn send_to(socket: UdpSocket, address: Str, bytes: Array[u8]) -> [#Ok(usize) | #IoError(Str) | #Closed | #Timeout]
/// Read up to count bytes.
pub effect fn TcpStream.read(self, count: usize) -> [#Ok(Array[u8]) | #IoError(Str) | #Closed | #Timeout]
/// Write the supplied bytes.
pub effect fn TcpStream.write(self, bytes: Array[u8]) -> [#Ok(()) | #IoError(Str) | #Closed | #Timeout]
/// Accept the next connection.
pub effect fn TcpListener.accept(self) -> [#Ok(TcpStream) | #IoError(Str) | #Closed | #Timeout]
/// Send a datagram.
pub effect fn UdpSocket.send_to(self, address: Str, bytes: Array[u8]) -> [#Ok(usize) | #IoError(Str) | #Closed | #Timeout]
/// Read a datagram.
pub effect fn UdpSocket.recv(self, count: usize) -> [#Ok(Array[u8]) | #IoError(Str) | #Closed | #Timeout]
/// Read a datagram.
pub effect fn UdpSocket.recv_from(self, count: usize) -> [#Ok(Array[u8]) | #IoError(Str) | #Closed | #Timeout]
/// Set a read timeout in milliseconds.
pub effect fn TcpStream.set_read_timeout(self, ms: u64) -> [#Ok(()) | #IoError(Str) | #Closed]
/// Set a read timeout in milliseconds.
pub effect fn UdpSocket.set_read_timeout(self, ms: u64) -> [#Ok(()) | #IoError(Str) | #Closed]
/// Close the socket.
pub effect fn TcpStream.close(self) -> [#Ok(()) | #IoError(Str) | #Closed]
/// Close the socket.
pub effect fn TcpListener.close(self) -> [#Ok(()) | #IoError(Str) | #Closed]
/// Close the socket.
pub effect fn UdpSocket.close(self) -> [#Ok(()) | #IoError(Str) | #Closed]
/// Return the bound address.
pub effect fn TcpStream.local_addr(self) -> [#Ok(Str) | #IoError(Str) | #Closed]
/// Return the bound address.
pub effect fn TcpListener.local_addr(self) -> [#Ok(Str) | #IoError(Str) | #Closed]
/// Return the bound address.
pub effect fn UdpSocket.local_addr(self) -> [#Ok(Str) | #IoError(Str) | #Closed]
