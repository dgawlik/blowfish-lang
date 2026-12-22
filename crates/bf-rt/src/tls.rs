//! Blocking TLS transport behind the ordinary runtime stream handle.
//!
//! This module wraps a standard [`TcpStream`] together with a `rustls` client or
//! server [`Connection`] so [`crate::os`] can expose TLS streams through the same
//! [`os::Object`](crate::os) handle operations used for plaintext TCP sockets. No
//! HTTP or other application bytes are exchanged until TLS authentication and ALPN
//! (`http/1.1`) negotiation have completed.
//!
//! # Key Abstractions & Design Choices
//! - [`Tls`]: Pairs the underlying socket with the `rustls` state machine and exposes
//!   blocking `connect`, `accept`, `read`, `write_all`, and `close` operations.
//! - **Explicit Crypto Provider**: Every client and server configuration binds the
//!   `ring` provider explicitly via [`provider`], ensuring portability across
//!   standalone MinGW and musl builds and isolating the runtime from any other
//!   `rustls` provider linked into the process.
//! - **Trust Store Isolation**: Public CA connections share a lazily initialized
//!   [`ClientConfig`] backed by `webpki_roots`, whereas custom-CA connections build
//!   a per-call configuration so private trust anchors and session tickets never
//!   leak across requests.
use rustls::{
    ClientConfig, ClientConnection, Connection, RootCertStore, ServerConfig, ServerConnection,
    Stream,
    crypto::ring,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject},
};
use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, OnceLock},
    time::Duration,
};

/// Blocking TLS stream pairing an owned TCP socket with a `rustls` state machine.
///
/// Instances are constructed only through [`Tls::connect`] or [`Tls::accept`], so
/// every live `Tls` value has already completed its initial TLS handshake and has
/// socket read/write timeouts configured. The struct is boxed inside `os::Object::Tls`
/// to keep the OS handle enum compact.
pub(super) struct Tls {
    /// Underlying TCP socket.
    ///
    /// Exposed to `crate::os` so handle operations such as `LocalAddr` and
    /// `Timeout` can query or update the socket directly without duplicating
    /// wrappers on [`Tls`].
    pub socket: TcpStream,
    /// Client or server `rustls` protocol state machine driving framing and alerts.
    conn: Connection,
}

/// Parses one or more PEM-encoded X.509 certificates into owned DER structures.
///
/// # Errors
/// Returns [`io::ErrorKind::Other`] if `pem` contains malformed PEM data or yields
/// zero certificates.
fn certificates(pem: &[u8]) -> io::Result<Vec<CertificateDer<'static>>> {
    let chain = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    if chain.is_empty() {
        return Err(io::Error::other("expected a PEM certificate"));
    }
    Ok(chain)
}

/// Returns the `rustls` cryptographic provider used for all TLS configurations.
///
/// Selecting `ring` keeps the runtime portable across the standalone MinGW and
/// musl builds by providing classical TLS 1.2/1.3 without hybrid post-quantum
/// key-exchange groups.
#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(ring::default_provider())
}

/// Builds a shared `http/1.1` client TLS configuration rooted in `roots`.
///
/// Explicitly binds [`provider`] rather than relying on `rustls`'s process-global
/// default provider so the configuration remains valid even when the package
/// manager links a second provider into the same binary. Client certificate
/// authentication is disabled.
///
/// # Errors
/// Returns [`io::ErrorKind::Other`] if the safe default TLS protocol versions are
/// rejected by the provider.
fn client_config(roots: RootCertStore) -> io::Result<Arc<ClientConfig>> {
    // Select our provider explicitly, even when the package manager links another.
    let mut config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols.push(b"http/1.1".to_vec());
    Ok(Arc::new(config))
}

impl Tls {
    /// Connects to `address` over TCP and completes a blocking client TLS handshake.
    ///
    /// # Arguments
    /// - `address`: Target in `host:port` form (IPv6 literals may be wrapped in
    ///   `[...]`). The host component is passed verbatim to `rustls` for SNI and
    ///   certificate verification.
    /// - `ms`: Read/write timeout in milliseconds applied to the socket for the
    ///   handshake and subsequent I/O. Note that the initial TCP `connect` call
    ///   itself uses the OS default timeout.
    /// - `ca`: Optional PEM-encoded root certificate bundle. When empty, a
    ///   process-wide cached [`ClientConfig`] trusting `webpki_roots` is reused.
    ///   When non-empty, a fresh [`RootCertStore`] and [`ClientConfig`] are built
    ///   so private trust anchors and their session cache stay local to this request.
    ///
    /// # Errors
    /// Returns an error if `address` lacks a port, the host is not a valid DNS name
    /// or IP literal, `ca` is invalid or empty PEM, TCP connection fails, or the
    /// TLS handshake fails or times out.
    pub fn connect(address: &str, ms: u64, ca: &[u8]) -> io::Result<Box<Self>> {
        static DEFAULT: OnceLock<Arc<ClientConfig>> = OnceLock::new();
        // address is the parsed host:port. Never use a resolved IP in place of
        // a DNS name for SNI or certificate verification.
        let (host, _) = address
            .rsplit_once(':')
            .ok_or_else(|| io::Error::other("missing port"))?;
        let host = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        let name = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
        let config = if ca.is_empty() {
            if let Some(config) = DEFAULT.get() {
                config.clone()
            } else {
                let roots =
                    RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                let config = client_config(roots)?;
                DEFAULT.get_or_init(|| config).clone()
            }
        } else {
            // Keep private anchors and their session cache local to this request.
            let mut roots = RootCertStore::empty();
            for cert in certificates(ca)? {
                roots.add(cert).map_err(io::Error::other)?;
            }
            client_config(roots)?
        };
        let conn = ClientConnection::new(config, name).map_err(io::Error::other)?;
        Self::handshake(TcpStream::connect(address)?, conn.into(), ms)
    }

    /// Accepts one TCP connection from `listener` and completes a blocking server
    /// TLS handshake.
    ///
    /// Uses [`provider`] with safe default protocol versions, no client
    /// authentication, and ALPN advertising `http/1.1`. A fixed 5,000 ms read/write
    /// timeout is applied to the accepted socket during [`Self::handshake`] and
    /// remains active until the caller changes it via `self.socket`.
    ///
    /// # Arguments
    /// - `listener`: Bound TCP listener awaiting an incoming peer.
    /// - `chain`: PEM-encoded server certificate chain.
    /// - `key`: PEM-encoded private key matching the leaf certificate in `chain`.
    ///
    /// # Errors
    /// Returns an error if `key` or `chain` cannot be parsed or do not match, if
    /// accepting the TCP connection fails, or if the TLS handshake fails or times
    /// out.
    pub fn accept(listener: &TcpListener, chain: &[u8], key: &[u8]) -> io::Result<Box<Self>> {
        let key = PrivateKeyDer::from_pem_slice(key).map_err(io::Error::other)?;
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_no_client_auth()
            .with_single_cert(certificates(chain)?, key)
            .map_err(io::Error::other)?;
        config.alpn_protocols.push(b"http/1.1".to_vec());
        let conn = ServerConnection::new(Arc::new(config)).map_err(io::Error::other)?;
        Self::handshake(listener.accept()?.0, conn.into(), 5000)
    }

    /// Applies symmetric socket timeouts and drives `conn` until the TLS handshake
    /// finishes.
    ///
    /// Both read and write timeouts are set to `ms` milliseconds and remain in
    /// effect on the returned [`Tls::socket`]. Passing `0` propagates the OS
    /// `InvalidInput` error from [`TcpStream::set_read_timeout`].
    ///
    /// # Errors
    /// Returns an error if configuring socket timeouts fails or if
    /// [`Connection::complete_io`] encounters an I/O, timeout, or TLS protocol error.
    fn handshake(mut socket: TcpStream, mut conn: Connection, ms: u64) -> io::Result<Box<Self>> {
        let timeout = Some(Duration::from_millis(ms));
        socket.set_read_timeout(timeout)?;
        socket.set_write_timeout(timeout)?;
        while conn.is_handshaking() {
            conn.complete_io(&mut socket)?;
        }
        Ok(Box::new(Self { socket, conn }))
    }

    /// Reads decrypted application bytes into `buf`, pulling TLS records from
    /// `self.socket` as needed.
    ///
    /// Returns `0` once the peer signals a clean EOF.
    ///
    /// # Errors
    /// Propagates underlying socket I/O errors, read timeouts, and `rustls`
    /// protocol errors.
    pub fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // rustls::Stream requires the concrete ClientConnection or ServerConnection.
        match &mut self.conn {
            Connection::Client(c) => Stream::new(c, &mut self.socket).read(buf),
            Connection::Server(c) => Stream::new(c, &mut self.socket).read(buf),
        }
    }

    /// Encrypts and writes all bytes in `data`, flushing pending TLS records to
    /// `self.socket` before returning.
    ///
    /// # Errors
    /// Propagates socket write errors, timeouts, [`io::ErrorKind::WriteZero`] if
    /// the socket accepts zero bytes while TLS data remains queued, and `rustls`
    /// protocol errors.
    pub fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        match &mut self.conn {
            Connection::Client(c) => Stream::new(c, &mut self.socket).write_all(data)?,
            Connection::Server(c) => Stream::new(c, &mut self.socket).write_all(data)?,
        }
        self.flush()
    }

    /// Drains all buffered encrypted bytes from `self.conn` into `self.socket`.
    ///
    /// # Errors
    /// Returns [`io::ErrorKind::WriteZero`] if the socket writes zero bytes while
    /// `self.conn.wants_write()` is still true, avoiding an unbounded retry loop.
    fn flush(&mut self) -> io::Result<()> {
        while self.conn.wants_write() {
            if self.conn.write_tls(&mut self.socket)? == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
        }
        Ok(())
    }

    /// Sends a TLS `close_notify` alert and flushes it to the peer.
    ///
    /// This performs a half-close of the TLS send direction without waiting for the
    /// peer's reciprocal `close_notify`. Callers (`crate::os`) detach the handle
    /// before invoking `close` so the underlying TCP socket is dropped immediately
    /// afterward even if flushing the alert fails.
    ///
    /// # Errors
    /// Propagates any error encountered while flushing the queued `close_notify`
    /// record.
    pub fn close(&mut self) -> io::Result<()> {
        self.conn.send_close_notify();
        self.flush()
    }
}
