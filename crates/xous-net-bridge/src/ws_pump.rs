use std::io;
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use libsignal_service::prelude::ProtobufMessage;
use libsignal_service::proto::envelope::Type;
use libsignal_service::proto::{Envelope, WebSocketMessage};
use libsignal_service::transport::{BasicAuth, HeaderMap, HttpError, WebSocketChannels, WsFrame};
use rustls::ClientConfig;
use tungstenite::client::IntoClientRequest;
use tungstenite::handshake::{HandshakeError, HandshakeRole};
use tungstenite::protocol::{CloseFrame, Message, WebSocket};

use crate::timing::{clock_ms, mark_at};
use crate::tls::{RustlsStream, tls_connect_with_config};

const FRAME_CHANNEL_CAPACITY: usize = 16;
const READ_WITH_LOCK: Duration = Duration::from_millis(10);
const WAIT_WITHOUT_LOCK: Duration = Duration::from_secs(5);
const TIMED_FRAME_BYTES: usize = 64 * 1024;
const SERVER_TIME: &str = "x-signal-timestamp";

pub const SIGNED_IN_403: &str = "403 on the signed-in websocket";

pub(crate) async fn connect_websocket(
    config: Arc<ClientConfig>,
    url: url::Url,
    headers: HeaderMap,
    auth: Option<BasicAuth>,
) -> Result<WebSocketChannels, HttpError> {
    let (handshake_done_tx, handshake_done_rx) = async_channel::bounded(1);
    let (out_tx, out_rx) = async_channel::bounded::<WsFrame>(FRAME_CHANNEL_CAPACITY);
    let (in_tx, in_rx) = async_channel::bounded::<Result<WsFrame, HttpError>>(FRAME_CHANNEL_CAPACITY);

    std::thread::Builder::new()
        .name("xous-net-bridge-ws-setup".into())
        .spawn(move || {
            let connected = handshake(config, url, headers, auth).and_then(|ws| {
                let sock =
                    reader_socket(&ws).map_err(|e| HttpError::Network(format!("ws reader socket: {e}")))?;
                Ok((ws, sock))
            });
            let (ws, sock) = match connected {
                Ok(connected) => connected,
                Err(e) => {
                    let _ = handshake_done_tx.send_blocking(Err(e));
                    return;
                }
            };
            let ws = Arc::new(Mutex::new(ws));
            let _ = handshake_done_tx.send_blocking(Ok(()));

            let reader_ws = Arc::clone(&ws);
            let reader_tx = in_tx.clone();
            let reader = std::thread::Builder::new()
                .name("xous-net-bridge-ws-reader".into())
                .spawn(move || reader_loop(reader_ws, sock, reader_tx))
                .expect("ws reader thread spawn");

            let writer_ws = Arc::clone(&ws);
            let writer = std::thread::Builder::new()
                .name("xous-net-bridge-ws-writer".into())
                .spawn(move || writer_loop(writer_ws, out_rx))
                .expect("ws writer thread spawn");

            let _ = reader.join();
            let _ = writer.join();
            drop(in_tx);
        })
        .map_err(|e| HttpError::Network(format!("ws setup thread spawn: {e}")))?;

    handshake_done_rx.recv().await.map_err(|_| HttpError::Network("ws setup thread died".to_string()))??;

    Ok(WebSocketChannels { outgoing: out_tx, incoming: in_rx })
}

fn handshake(
    config: Arc<ClientConfig>,
    url: url::Url,
    headers: HeaderMap,
    auth: Option<BasicAuth>,
) -> Result<WebSocket<RustlsStream>, HttpError> {
    let host = url.host_str().ok_or_else(|| HttpError::InvalidUrl("missing host".to_string()))?.to_string();
    let port = url.port_or_known_default().unwrap_or(443);

    let stream = tls_connect_with_config(&host, port, config)
        .map_err(|e| HttpError::Network(format!("tls connect: {e}")))?;

    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|e| HttpError::Network(format!("ws client_request: {e}")))?;
    let req_headers = request.headers_mut();
    for (name, value) in &headers {
        req_headers.insert(name, value.clone());
    }
    let signed_in = auth.is_some();
    if let Some(BasicAuth { username, password }) = auth {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let encoded = STANDARD.encode(format!("{username}:{password}").as_bytes());
        if let Ok(v) = http::HeaderValue::try_from(format!("Basic {encoded}")) {
            req_headers.insert(http::header::AUTHORIZATION, v);
        }
    }

    let (ws, resp) = tungstenite::client(request, stream).map_err(|e| handshake_error(e, signed_in))?;
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    tracing::info!("ws server time: {}", server_time(resp.headers(), now_ms));
    Ok(ws)
}

fn server_time(headers: &HeaderMap, now_ms: u64) -> String {
    let Some(value) = headers.get(SERVER_TIME) else {
        return "not given".to_string();
    };
    match value.to_str().ok().and_then(|v| v.parse::<u64>().ok()) {
        Some(server_ms) => {
            let ahead_ms = i128::from(now_ms) - i128::from(server_ms);
            format!("{server_ms}, this clock is ahead by {ahead_ms} ms")
        }
        None => "unreadable".to_string(),
    }
}

fn handshake_error<R: HandshakeRole>(e: HandshakeError<R>, signed_in: bool) -> HttpError {
    match &e {
        HandshakeError::Failure(tungstenite::Error::Http(r)) if signed_in && r.status() == 403 => {
            HttpError::Network(format!("ws handshake: {e} ({SIGNED_IN_403})"))
        }
        _ => HttpError::Network(format!("ws handshake: {e}")),
    }
}

fn reader_socket(ws: &WebSocket<RustlsStream>) -> io::Result<TcpStream> {
    let sock = ws.get_ref().sock.try_clone()?;
    sock.set_read_timeout(Some(READ_WITH_LOCK))?;
    Ok(sock)
}

// Not a non-blocking read: on Xous that never reports that the server has closed.
fn wait_for_data(sock: &TcpStream) -> io::Result<()> {
    sock.set_read_timeout(Some(WAIT_WITHOUT_LOCK))?;
    let _ = sock.peek(&mut [0]);
    sock.set_read_timeout(Some(READ_WITH_LOCK))
}

fn envelope_time(frame: &[u8]) -> Option<u64> {
    if frame.len() > TIMED_FRAME_BYTES {
        return None;
    }
    let request = WebSocketMessage::decode(frame).ok()?.request?;
    if !request.is_signal_service_envelope() {
        return None;
    }
    let envelope = Envelope::decode(request.body?.as_slice()).ok()?;
    match envelope.r#type() {
        Type::PrekeyBundle | Type::PlaintextContent => envelope.server_timestamp,
        _ => envelope.timestamp,
    }
}

fn reader_loop(
    ws: Arc<Mutex<WebSocket<RustlsStream>>>,
    sock: TcpStream,
    tx: async_channel::Sender<Result<WsFrame, HttpError>>,
) {
    let mut frame_count: u64 = 0;
    loop {
        let _perf_read_start = std::time::Instant::now();
        let msg = {
            let mut guard = match ws.lock() {
                Ok(g) => g,
                Err(_) => {
                    tracing::warn!(frame_count, "ws reader: mutex poisoned, exiting");
                    break;
                }
            };
            guard.read()
        };
        let _perf_read_ms = _perf_read_start.elapsed().as_millis();
        let read_at = clock_ms();

        let (kind, payload_len, frame) = match msg {
            Ok(Message::Binary(b)) => {
                let len = b.len();
                ("Binary", len, Ok(WsFrame::Binary(b)))
            }
            Ok(Message::Text(s)) => {
                let len = s.len();
                ("Text", len, Ok(WsFrame::Text(s)))
            }
            Ok(Message::Ping(b)) => {
                let len = b.len();
                ("Ping", len, Ok(WsFrame::Ping(b)))
            }
            Ok(Message::Pong(b)) => {
                let len = b.len();
                ("Pong", len, Ok(WsFrame::Pong(b)))
            }
            Ok(Message::Close(frame)) => {
                let (code, reason) = match frame {
                    Some(CloseFrame { code, reason }) => (code.into(), reason.into_owned()),
                    None => (1005, String::new()),
                };
                frame_count += 1;
                tracing::info!(frame_count, kind = "Close", code, "ws reader: recv frame, exiting",);
                let _ = tx.send_blocking(Ok(WsFrame::Close { code, reason }));
                break;
            }
            Ok(Message::Frame(_)) => continue,
            Err(tungstenite::Error::ConnectionClosed) => {
                tracing::info!(frame_count, "ws reader: ConnectionClosed, exiting");
                break;
            }
            Err(tungstenite::Error::AlreadyClosed) => {
                tracing::info!(frame_count, "ws reader: AlreadyClosed, exiting");
                break;
            }
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
            {
                if tx.is_closed() {
                    tracing::info!(frame_count, "ws reader: receiver dropped, exiting");
                    break;
                }
                if let Err(e) = wait_for_data(&sock) {
                    tracing::warn!(frame_count, error = %e, "ws reader: setting the read timeout failed");
                }
                continue;
            }
            Err(e) => {
                let s = format!("{e}");
                tracing::warn!(frame_count, error = %s, "ws reader: read err, forwarding");
                ("Err", 0, Err(HttpError::Network(format!("ws read: {s}"))))
            }
        };

        frame_count += 1;
        tracing::info!(frame_count, kind, payload_len, "ws reader: recv frame");
        tracing::info!(
            "perf/net: ws recv kind={} payload_len={} read_ms={}",
            kind,
            payload_len,
            _perf_read_ms
        );

        let time = match &frame {
            Ok(WsFrame::Binary(b)) if cfg!(feature = "timing-marks") => envelope_time(b),
            _ => None,
        };
        if tx.send_blocking(frame).is_err() {
            tracing::warn!(frame_count, "ws reader: tx send_blocking failed (receiver gone), exiting");
            break;
        }
        if let Some(ts) = time {
            mark_at("recv-frame", ts, read_at);
        }
    }
    tracing::info!(frame_count, "ws reader: loop exited");
}

fn writer_loop(ws: Arc<Mutex<WebSocket<RustlsStream>>>, rx: async_channel::Receiver<WsFrame>) {
    let mut frame_count: u64 = 0;
    while let Ok(frame) = rx.recv_blocking() {
        frame_count += 1;
        let (kind, payload_len) = match &frame {
            WsFrame::Binary(b) => ("Binary", b.len()),
            WsFrame::Text(s) => ("Text", s.len()),
            WsFrame::Ping(b) => ("Ping", b.len()),
            WsFrame::Pong(b) => ("Pong", b.len()),
            WsFrame::Close { .. } => ("Close", 0),
        };
        tracing::info!(frame_count, kind, payload_len, "ws writer: dequeued frame");

        let msg = match frame {
            WsFrame::Binary(b) => Message::Binary(b),
            WsFrame::Text(s) => Message::Text(s),
            WsFrame::Ping(b) => Message::Ping(b),
            WsFrame::Pong(b) => Message::Pong(b),
            WsFrame::Close { code, reason } => Message::Close(Some(CloseFrame {
                code: tungstenite::protocol::frame::coding::CloseCode::from(code),
                reason: reason.into(),
            })),
        };

        let _perf_send_start = std::time::Instant::now();
        let send_result = {
            let mut guard = match ws.lock() {
                Ok(g) => g,
                Err(_) => {
                    tracing::warn!(frame_count, "ws writer: mutex poisoned, exiting");
                    break;
                }
            };
            guard.send(msg)
        };
        let _perf_send_ms = _perf_send_start.elapsed().as_millis();

        match send_result {
            Ok(()) => {
                tracing::info!(frame_count, kind, payload_len, "ws writer: send ok");
                tracing::info!(
                    "perf/net: ws send kind={} payload_len={} send_ms={}",
                    kind,
                    payload_len,
                    _perf_send_ms
                );
            }
            Err(e) => {
                let write_timed_out = matches!(&e,
                    tungstenite::Error::Io(io_err)
                        if io_err.kind() == std::io::ErrorKind::TimedOut
                            || io_err.kind() == std::io::ErrorKind::WouldBlock);
                tracing::warn!(frame_count, kind, ?e, write_timed_out, "ws writer: send failed, exiting");
                tracing::info!(
                    "perf/net: ws send_err kind={} payload_len={} send_ms={} write_timed_out={} err={:?}",
                    kind,
                    payload_len,
                    _perf_send_ms,
                    write_timed_out,
                    e
                );
                break;
            }
        }
    }
    tracing::info!(frame_count, "ws writer: loop exited");
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    use libsignal_service::proto::{WebSocketRequestMessage, WebSocketResponseMessage};
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use rustls::{RootCertStore, ServerConfig, ServerConnection, StreamOwned};

    use super::*;

    const ENVELOPE_PATH: &str = "/api/v1/message";

    fn tls_configs() -> (Arc<ServerConfig>, Arc<ClientConfig>) {
        let key_pair = rcgen::KeyPair::generate().expect("keypair");
        let cert = rcgen::CertificateParams::new(vec!["localhost".to_string()])
            .expect("params")
            .self_signed(&key_pair)
            .expect("self-sign");
        let cert_der = cert.der().clone();
        let key_der = PrivatePkcs8KeyDer::from(key_pair.serialize_der());

        let server_config = Arc::new(
            ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der.clone()], key_der.into())
                .expect("server config"),
        );

        let mut roots = RootCertStore::empty();
        roots.add(cert_der).expect("trust test cert");
        let client_config =
            Arc::new(ClientConfig::builder().with_root_certificates(roots).with_no_client_auth());

        (server_config, client_config)
    }

    #[test]
    fn abandoned_pump_tears_down_on_idle_ws() {
        let (server_config, client_config) = tls_configs();
        let listener = TcpListener::bind("localhost:0").expect("bind localhost");
        let port = listener.local_addr().expect("addr").port();

        let (server_done_tx, server_done_rx) = mpsc::channel();
        let srv_cfg = Arc::clone(&server_config);
        thread::spawn(move || {
            let (tcp, _) = listener.accept().expect("accept");
            let conn = ServerConnection::new(srv_cfg).expect("server conn");
            let stream = StreamOwned::new(conn, tcp);
            let mut ws = tungstenite::accept(stream).expect("ws accept");
            loop {
                match ws.read() {
                    Ok(_) => continue,
                    Err(_) => break,
                }
            }
            let _ = server_done_tx.send(());
        });

        let url = url::Url::parse(&format!("wss://localhost:{port}/")).expect("url");
        let channels =
            futures_lite::future::block_on(connect_websocket(client_config, url, HeaderMap::new(), None))
                .expect("connect_websocket");
        drop(channels);

        match server_done_rx.recv_timeout(Duration::from_secs(20)) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("abandoned pump never tore down: reader thread is leaked")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("test server thread exited without signalling (harness failure, not the leak)")
            }
        }
    }

    #[test]
    fn a_write_does_not_wait_for_the_reader() {
        let (server_config, client_config) = tls_configs();
        let listener = TcpListener::bind("localhost:0").expect("bind localhost");
        let port = listener.local_addr().expect("addr").port();

        let (arrived_tx, arrived_rx) = mpsc::channel();
        thread::spawn(move || {
            let (tcp, _) = listener.accept().expect("accept");
            let conn = ServerConnection::new(server_config).expect("server conn");
            let mut ws = tungstenite::accept(StreamOwned::new(conn, tcp)).expect("ws accept");
            while let Ok(Message::Binary(_)) = ws.read() {
                let _ = arrived_tx.send(Instant::now());
            }
        });

        let url = url::Url::parse(&format!("wss://localhost:{port}/")).expect("url");
        let channels =
            futures_lite::future::block_on(connect_websocket(client_config, url, HeaderMap::new(), None))
                .expect("connect_websocket");

        let mut waits = Vec::new();
        let after_the_first_wait = WAIT_WITHOUT_LOCK + Duration::from_millis(300);
        let pauses = [Duration::from_millis(300); 5].into_iter().chain([after_the_first_wait]);
        for pause in pauses {
            thread::sleep(pause);
            let sent = Instant::now();
            channels.outgoing.send_blocking(WsFrame::Binary(vec![0; 1000])).expect("writer is alive");
            let arrived = arrived_rx.recv_timeout(Duration::from_secs(20)).expect("the frame arrives");
            waits.push(arrived.duration_since(sent));
        }
        println!("waits: {waits:?}");
        assert!(waits.iter().all(|w| *w < Duration::from_millis(200)), "{waits:?}");
    }

    #[test]
    fn frames_in_pieces_arrive_whole_while_writing() {
        const TO_SERVER: u8 = 100;
        const TO_CLIENT: u8 = 10;
        let (server_config, client_config) = tls_configs();
        let listener = TcpListener::bind("localhost:0").expect("bind localhost");
        let server_addr = listener.local_addr().expect("addr");
        let relay = TcpListener::bind("localhost:0").expect("bind localhost");
        let relay_port = relay.local_addr().expect("addr").port();

        thread::spawn(move || {
            let (mut client, _) = relay.accept().expect("accept");
            let mut server = TcpStream::connect(server_addr).expect("connect");
            let (mut from_client, mut to_server) =
                (client.try_clone().expect("clone"), server.try_clone().expect("clone"));
            thread::spawn(move || std::io::copy(&mut from_client, &mut to_server));
            let mut piece = [0; 700];
            while let Ok(n @ 1..) = server.read(&mut piece) {
                if client.write_all(&piece[..n]).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
        });

        let (all_read_tx, all_read_rx) = mpsc::channel();
        thread::spawn(move || {
            let (tcp, _) = listener.accept().expect("accept");
            let conn = ServerConnection::new(server_config).expect("server conn");
            let mut ws = tungstenite::accept(StreamOwned::new(conn, tcp)).expect("ws accept");
            for i in 0..TO_SERVER {
                assert_eq!(ws.read().expect("read"), Message::Binary(vec![i; 3000]));
                if i % (TO_SERVER / TO_CLIENT) == 0 {
                    ws.send(Message::Binary(vec![i; 20_000])).expect("send");
                }
            }
            all_read_tx.send(()).expect("test is waiting");
            let _ = ws.read();
        });

        let url = url::Url::parse(&format!("wss://localhost:{relay_port}/")).expect("url");
        let channels =
            futures_lite::future::block_on(connect_websocket(client_config, url, HeaderMap::new(), None))
                .expect("connect_websocket");

        let outgoing = channels.outgoing.clone();
        thread::spawn(move || {
            for i in 0..TO_SERVER {
                outgoing.send_blocking(WsFrame::Binary(vec![i; 3000])).expect("writer is alive");
            }
        });
        let (frame_tx, frame_rx) = mpsc::channel();
        let incoming = channels.incoming.clone();
        thread::spawn(move || {
            while let Ok(frame) = incoming.recv_blocking() {
                let _ = frame_tx.send(frame);
            }
        });
        for i in 0..TO_CLIENT {
            match frame_rx.recv_timeout(Duration::from_secs(60)).expect("a frame in time") {
                Ok(WsFrame::Binary(b)) => {
                    assert!(b == vec![i * (TO_SERVER / TO_CLIENT); 20_000], "frame {i}")
                }
                Ok(_) => panic!("frame {i} is not binary"),
                Err(e) => panic!("frame {i}: {e}"),
            }
        }
        all_read_rx.recv_timeout(Duration::from_secs(60)).expect("the server got every frame whole");
    }

    fn frame(path: &str, envelope: Envelope) -> Vec<u8> {
        let request = WebSocketRequestMessage {
            verb: Some("PUT".into()),
            path: Some(path.into()),
            body: Some(envelope.encode_to_vec()),
            ..Default::default()
        };
        WebSocketMessage { request: Some(request), ..Default::default() }.encode_to_vec()
    }

    fn envelope(kind: Type) -> Envelope {
        Envelope {
            r#type: Some(kind.into()),
            timestamp: Some(1000),
            server_timestamp: Some(2000),
            ..Default::default()
        }
    }

    #[test]
    fn the_time_of_an_envelope_is_the_one_the_library_gives_its_message() {
        for (kind, time) in [
            (Type::Ciphertext, 1000),
            (Type::UnidentifiedSender, 1000),
            (Type::PrekeyBundle, 2000),
            (Type::PlaintextContent, 2000),
        ] {
            assert_eq!(envelope_time(&frame(ENVELOPE_PATH, envelope(kind))), Some(time), "{kind:?}");
        }
    }

    #[test]
    fn a_frame_without_a_readable_envelope_has_no_time() {
        let whole = frame(ENVELOPE_PATH, envelope(Type::Ciphertext));
        let response = WebSocketMessage {
            response: Some(WebSocketResponseMessage { body: Some(whole.clone()), ..Default::default() }),
            ..Default::default()
        };
        let large = Envelope { content: Some(vec![0; TIMED_FRAME_BYTES]), ..envelope(Type::Ciphertext) };
        for (what, bytes) in [
            ("response", response.encode_to_vec()),
            ("queue empty", frame("/api/v1/queue/empty", envelope(Type::Ciphertext))),
            ("envelope without a time", frame(ENVELOPE_PATH, Envelope::default())),
            ("broken", whole[..whole.len() - 1].to_vec()),
            ("large", frame(ENVELOPE_PATH, large)),
        ] {
            assert_eq!(envelope_time(&bytes), None, "{what}");
        }
    }

    #[test]
    fn the_server_time_is_compared_with_the_clock() {
        for (value, line) in [
            (None, "not given"),
            (Some("1000"), "1000, this clock is ahead by 500 ms"),
            (Some("2500"), "2500, this clock is ahead by -1000 ms"),
            (Some("0"), "0, this clock is ahead by 1500 ms"),
            (
                Some("18446744073709551615"),
                "18446744073709551615, this clock is ahead by -18446744073709550115 ms",
            ),
            (Some("18446744073709551616"), "unreadable"),
            (Some("-1"), "unreadable"),
            (Some("soon"), "unreadable"),
            (Some(""), "unreadable"),
        ] {
            let mut headers = HeaderMap::new();
            if let Some(value) = value {
                headers.insert("X-Signal-Timestamp", value.parse().expect("header value"));
            }
            assert_eq!(server_time(&headers, 1500), line, "{value:?}");
        }
    }

    struct CannedServer(std::io::Cursor<Vec<u8>>);

    impl std::io::Read for CannedServer {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> { self.0.read(buf) }
    }

    impl std::io::Write for CannedServer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> { Ok(buf.len()) }

        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }

    fn error_for(status: &str, signed_in: bool) -> String {
        let reply = format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\n\r\n");
        let server = CannedServer(std::io::Cursor::new(reply.into_bytes()));
        match tungstenite::client("ws://localhost/", server) {
            Ok(_) => panic!("{status} must not open a websocket"),
            Err(e) => handshake_error(e, signed_in).to_string(),
        }
    }

    #[test]
    fn a_signed_in_403_is_marked() {
        let err = error_for("403 Forbidden", true);
        assert!(err.contains("ws handshake: HTTP error: 403 Forbidden"), "{err}");
        assert!(err.contains(SIGNED_IN_403), "{err}");
    }

    #[test]
    fn other_handshake_errors_are_not_marked() {
        for (status, signed_in) in [
            ("403 Forbidden", false),
            ("401 Unauthorized", true),
            ("429 Too Many Requests", true),
            ("500 Internal Server Error", true),
            ("503 Service Unavailable", true),
        ] {
            let err = error_for(status, signed_in);
            assert!(!err.contains(SIGNED_IN_403), "{status} signed_in={signed_in}: {err}");
        }
    }
}
