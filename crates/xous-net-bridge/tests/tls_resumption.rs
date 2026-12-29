use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::server::{ServerConnection, ServerSessionMemoryCache, StoresServerSessions};
use rustls::{RootCertStore, ServerConfig};
use xous_net_bridge::{RustlsStream, build_tls_config, tls_connect_with_config};

#[derive(Debug)]
struct CountingSessions {
    inner: Arc<ServerSessionMemoryCache>,
    issued: AtomicUsize,
    presented: AtomicUsize,
}

impl StoresServerSessions for CountingSessions {
    fn put(&self, key: Vec<u8>, value: Vec<u8>) -> bool {
        self.issued.fetch_add(1, Ordering::SeqCst);
        self.inner.put(key, value)
    }

    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.presented.fetch_add(1, Ordering::SeqCst);
        self.inner.get(key)
    }

    fn take(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.presented.fetch_add(1, Ordering::SeqCst);
        self.inner.take(key)
    }

    fn can_cache(&self) -> bool { true }
}

fn mint_self_signed() -> (
    rcgen::Certificate,
    rustls::pki_types::CertificateDer<'static>,
    PrivatePkcs8KeyDer<'static>,
    RootCertStore,
) {
    let key_pair = rcgen::KeyPair::generate().expect("keypair");
    let cert = rcgen::CertificateParams::new(vec!["localhost".to_string()])
        .expect("cert params")
        .self_signed(&key_pair)
        .expect("self-signed");
    let cert_der = rustls::pki_types::CertificateDer::from(cert.der().to_vec());
    let key_der = PrivatePkcs8KeyDer::from(key_pair.serialize_der());

    let mut roots = RootCertStore::empty();
    roots.add(cert_der.clone()).expect("add self-signed cert as root");
    (cert, cert_der, key_der, roots)
}

fn build_test_server_config(
    cert_der: rustls::pki_types::CertificateDer<'static>,
    key_der: PrivatePkcs8KeyDer<'static>,
) -> Arc<ServerConfig> {
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], rustls::pki_types::PrivateKeyDer::Pkcs8(key_der))
        .expect("server config");
    Arc::new(config)
}

fn run_server(port: u16, n_handshakes: usize, server_config: Arc<ServerConfig>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind");
        for _ in 0..n_handshakes {
            let (mut sock, _peer) = listener.accept().expect("accept");
            sock.set_read_timeout(Some(Duration::from_secs(5))).ok();
            let mut srv = ServerConnection::new(Arc::clone(&server_config)).expect("server conn");
            srv.complete_io(&mut sock).expect("server complete_io");
            srv.writer().write_all(b"hi\n").expect("server write");
            srv.complete_io(&mut sock).expect("server complete_io flush");
            let mut close_buf = [0u8; 64];
            let _ = sock.read(&mut close_buf);
        }
    })
}

fn drive_client_handshake(stream: &mut RustlsStream) {
    stream.flush().expect("client flush");
    let mut buf = [0u8; 8];
    let n = stream.read(&mut buf).expect("client read");
    assert!(n > 0, "expected greeting");
}

fn pick_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("port pick");
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

#[test]
fn no_connection_presents_a_ticket_of_an_earlier_one() {
    let (_cert, cert_der, key_der, roots) = mint_self_signed();
    let sessions = Arc::new(CountingSessions {
        inner: ServerSessionMemoryCache::new(8),
        issued: AtomicUsize::new(0),
        presented: AtomicUsize::new(0),
    });
    let mut server_config = build_test_server_config(cert_der, key_der);
    Arc::get_mut(&mut server_config).unwrap().session_storage = Arc::clone(&sessions) as _;

    let port = pick_port();
    let server = run_server(port, 3, server_config);
    thread::sleep(Duration::from_millis(50));

    let client_config = build_tls_config(roots, &[]);
    for _ in 0..3 {
        let mut stream =
            tls_connect_with_config("localhost", port, Arc::clone(&client_config)).expect("connect");
        drive_client_handshake(&mut stream);
    }
    server.join().expect("server thread");

    assert!(sessions.issued.load(Ordering::SeqCst) >= 3, "the server gave out no tickets");
    assert_eq!(sessions.presented.load(Ordering::SeqCst), 0);
}

#[test]
fn a_config_built_for_each_call_connects_every_time() {
    let (_cert, cert_der, key_der, roots) = mint_self_signed();
    let port = pick_port();
    let server = run_server(port, 2, build_test_server_config(cert_der, key_der));
    thread::sleep(Duration::from_millis(50));

    for _ in 0..2 {
        let config = build_tls_config(roots.clone(), &[]);
        let mut stream = tls_connect_with_config("localhost", port, config).expect("connect");
        drive_client_handshake(&mut stream);
    }
    server.join().expect("server thread");
}
