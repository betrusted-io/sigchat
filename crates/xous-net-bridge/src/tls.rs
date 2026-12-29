use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use rustls::client::Resumption;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

pub type RustlsStream = StreamOwned<ClientConnection, TcpStream>;

pub fn build_tls_config(roots: RootCertStore, alpn: &[&[u8]]) -> Arc<ClientConfig> {
    let mut config = ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
    if !alpn.is_empty() {
        config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    }
    config.resumption = Resumption::disabled();
    Arc::new(config)
}

pub fn signal_production_roots() -> RootCertStore {
    parse_pem_roots(include_bytes!("../certs/signal-production.pem"))
        .expect("Signal production root CA bundled at build time should parse")
}

fn parse_pem_roots(pem: &[u8]) -> io::Result<RootCertStore> {
    let mut reader = std::io::BufReader::new(pem);
    let mut store = RootCertStore::empty();
    for cert in rustls_pemfile::certs(&mut reader) {
        let cert = cert?;
        store.add(cert).map_err(io::Error::other)?;
    }
    Ok(store)
}

// On Xous the limit stays on the connected socket and ends it when the peer is silent that long,
// so it must be longer than the 55 s between two keepalives.
const CONNECT_LIMIT: Duration = Duration::from_secs(120);

fn tcp_connect(addrs: impl Iterator<Item = SocketAddr>, limit: Duration) -> io::Result<TcpStream> {
    let mut failure = io::Error::new(io::ErrorKind::InvalidInput, "the name has no address");
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, limit) {
            Ok(sock) => return Ok(sock),
            Err(e) => failure = e,
        }
    }
    Err(failure)
}

pub fn tls_connect_with_config(host: &str, port: u16, config: Arc<ClientConfig>) -> io::Result<RustlsStream> {
    let t_start = std::time::Instant::now();
    tracing::info!("perf/net: tls_connect entry host={} port={}", host, port);
    let server_name =
        ServerName::try_from(host.to_string()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let _perf_sn_ms = t_start.elapsed().as_millis() as u64;
    let conn = ClientConnection::new(config, server_name).map_err(io::Error::other)?;
    let _perf_conn_ms = t_start.elapsed().as_millis() as u64;

    let sock = tcp_connect((host, port).to_socket_addrs()?, CONNECT_LIMIT)?;
    let setup_ms = t_start.elapsed().as_millis() as u64;
    tracing::info!(host, port, setup_ms, "tls_connect: setup-phase complete");
    tracing::info!(
        "perf/net: tls_connect exit host={} port={} server_name_ms={} client_conn_ms={} tcp_ms={} setup_total_ms={}",
        host,
        port,
        _perf_sn_ms,
        _perf_conn_ms - _perf_sn_ms,
        setup_ms - _perf_conn_ms,
        setup_ms
    );

    sock.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    sock.set_write_timeout(Some(std::time::Duration::from_secs(30)))?;

    let mut stream = StreamOwned::new(conn, sock);

    let hs_start = std::time::Instant::now();
    if let Err(e) = stream.conn.complete_io(&mut stream.sock) {
        tracing::info!(
            "perf/net: tls_handshake_error host={} port={} setup_total_ms={} handshake_ms={} err={}",
            host,
            port,
            setup_ms,
            hs_start.elapsed().as_millis() as u64,
            e
        );
        return Err(e);
    }
    let handshake_ms = hs_start.elapsed().as_millis() as u64;

    let proto = stream.conn.protocol_version().map(|v| format!("{:?}", v)).unwrap_or_else(|| "?".to_string());
    let cipher = stream
        .conn
        .negotiated_cipher_suite()
        .map(|s| format!("{:?}", s.suite()))
        .unwrap_or_else(|| "?".to_string());

    tracing::info!(
        "perf/net: tls_handshake host={} port={} handshake_ms={} proto={} cipher={}",
        host,
        port,
        handshake_ms,
        proto,
        cipher
    );

    Ok(stream)
}

#[cfg(test)]
mod connect_tests {
    use std::net::TcpListener;
    use std::os::fd::AsRawFd;
    use std::sync::mpsc;

    use super::*;

    unsafe extern "C" {
        fn listen(fd: i32, backlog: i32) -> i32;
    }

    // A full queue of waiting connections: Linux drops the next SYN, so a connect gets no answer.
    fn silent_listener() -> (TcpListener, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        assert_eq!(unsafe { listen(listener.as_raw_fd(), 0) }, 0);
        let waiting = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (listener, waiting)
    }

    fn connect_within_10s(addrs: Vec<SocketAddr>) -> io::Result<TcpStream> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || tx.send(tcp_connect(addrs.into_iter(), Duration::from_millis(300))));
        rx.recv_timeout(Duration::from_secs(10)).expect("the connect did not end")
    }

    #[test]
    fn a_connect_without_an_answer_ends() {
        let (silent, _waiting) = silent_listener();
        let err = connect_within_10s(vec![silent.local_addr().unwrap()]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn the_next_address_is_tried_after_a_silent_one() {
        let (silent, _waiting) = silent_listener();
        let live = TcpListener::bind("127.0.0.1:0").unwrap();
        let live_addr = live.local_addr().unwrap();
        let sock = connect_within_10s(vec![silent.local_addr().unwrap(), live_addr]).unwrap();
        assert_eq!(sock.peer_addr().unwrap(), live_addr);
    }

    #[test]
    fn no_address_is_an_error() {
        assert_eq!(connect_within_10s(vec![]).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }
}
