//! Blocking TLS transport behind the ordinary stream handle. No HTTP bytes
//! are exchanged until authentication and protocol negotiation have finished.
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

pub(super) struct Tls {
    pub socket: TcpStream,
    conn: Connection,
}

fn certificates(pem: &[u8]) -> io::Result<Vec<CertificateDer<'static>>> {
    let chain = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    if chain.is_empty() {
        return Err(io::Error::other("expected a PEM certificate"));
    }
    Ok(chain)
}

// Keep the runtime portable across the standalone MinGW and musl builds.
// The ring provider offers classical TLS 1.2/1.3 without hybrid post-quantum groups.
#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(ring::default_provider())
}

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

    fn handshake(mut socket: TcpStream, mut conn: Connection, ms: u64) -> io::Result<Box<Self>> {
        let timeout = Some(Duration::from_millis(ms));
        socket.set_read_timeout(timeout)?;
        socket.set_write_timeout(timeout)?;
        while conn.is_handshaking() {
            conn.complete_io(&mut socket)?;
        }
        Ok(Box::new(Self { socket, conn }))
    }

    pub fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &mut self.conn {
            Connection::Client(c) => Stream::new(c, &mut self.socket).read(buf),
            Connection::Server(c) => Stream::new(c, &mut self.socket).read(buf),
        }
    }

    pub fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        match &mut self.conn {
            Connection::Client(c) => Stream::new(c, &mut self.socket).write_all(data)?,
            Connection::Server(c) => Stream::new(c, &mut self.socket).write_all(data)?,
        }
        self.flush()
    }

    fn flush(&mut self) -> io::Result<()> {
        while self.conn.wants_write() {
            if self.conn.write_tls(&mut self.socket)? == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
        }
        Ok(())
    }

    pub fn close(&mut self) -> io::Result<()> {
        self.conn.send_close_notify();
        self.flush()
    }
}
