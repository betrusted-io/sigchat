use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use xous_net_bridge::{build_tls_config, signal_production_roots, tls_connect_with_config};

const CLOSE_NOTIFY: [u8; 7] = [0x15, 0x03, 0x03, 0x00, 0x02, 0x01, 0x00];

#[test]
fn close_notify_during_handshake_ends_the_connect() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (mut sock, _peer) = listener.accept().expect("accept");
        let mut client_hello = [0u8; 4096];
        assert!(sock.read(&mut client_hello).expect("read ClientHello") > 0);
        sock.write_all(&CLOSE_NOTIFY).expect("write close_notify");
    });

    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let config = build_tls_config(signal_production_roots(), &[]);
        tx.send(tls_connect_with_config("127.0.0.1", port, config).map(|_| ())).ok();
    });

    let result = rx.recv_timeout(Duration::from_secs(20)).expect("the connect did not return within 20 s");
    assert_eq!(result.expect_err("handshake cannot have completed").kind(), ErrorKind::UnexpectedEof);
    server.join().expect("server thread");
}
