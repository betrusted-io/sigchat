use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_executor::LocalExecutor;
use base64::prelude::*;
use presage::libsignal_service::prelude::{ProfileKey, ProtobufMessage};
use presage::libsignal_service::proto::{
    WebSocketMessage, WebSocketRequestMessage, WebSocketResponseMessage, web_socket_message::Type,
};
use presage::libsignal_service::protocol::{
    DeviceId, IdentityKeyPair, KeyPair, SenderCertificate, ServerCertificate, Timestamp, kem,
};
use presage::libsignal_service::transport::{
    self, BasicAuth, HeaderMap, HttpClient, HttpError, HttpRequest, HttpResponse, WebSocketChannels, WsFrame,
};
use presage::store::{ContentsStore, StateStore};

use super::*;

const OWN: &str = "00000000-0000-4000-8000-000000000001";
const PEER: &str = "00000000-0000-4000-8000-000000000003";

type Log = Arc<Mutex<Vec<String>>>;

struct FakeServer {
    log: Log,
}

#[async_trait::async_trait(?Send)]
impl HttpClient for FakeServer {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        Err(HttpError::Network("no http in this test".into()))
    }

    async fn connect_websocket(
        &self,
        _: url::Url,
        _: HeaderMap,
        auth: Option<BasicAuth>,
    ) -> Result<WebSocketChannels, HttpError> {
        let (outgoing, from_client) = async_channel::bounded(16);
        let (to_client, incoming) = async_channel::bounded(16);
        let log = self.log.clone();
        let name = if auth.is_some() { "signed-in" } else { "anonymous" };
        log.lock().unwrap().push(format!("{name} open"));
        std::thread::spawn(move || serve(name, log, from_client, to_client));
        Ok(WebSocketChannels { outgoing, incoming })
    }
}

fn keys() -> Vec<u8> {
    let mut rng = rand::rng();
    let identity = IdentityKeyPair::generate(&mut rng);
    let signed = KeyPair::generate(&mut rng);
    let kyber = kem::KeyPair::generate(kem::KeyType::Kyber1024, &mut rng);
    let sign = |b: &[u8]| identity.private_key().calculate_signature(b, &mut rand::rng()).unwrap();
    let b64 = |b: &[u8]| BASE64_STANDARD.encode(b);
    let (s, k) = (signed.public_key.serialize(), kyber.public_key.serialize());
    serde_json::to_vec(&serde_json::json!({
        "identityKey": b64(&identity.identity_key().serialize()),
        "devices": [{
            "deviceId": 1, "registrationId": 1,
            "signedPreKey": {"keyId": 1, "publicKey": b64(&s), "signature": b64(&sign(&s))},
            "pqPreKey": {"keyId": 1, "publicKey": b64(&k), "signature": b64(&sign(&k))},
        }],
    }))
    .unwrap()
}

fn serve(
    name: &str,
    log: Log,
    from_client: Receiver<WsFrame>,
    to_client: Sender<Result<WsFrame, HttpError>>,
) {
    let send = |m: WebSocketMessage| to_client.send_blocking(Ok(WsFrame::Binary(m.encode_to_vec())));
    while let Ok(frame) = from_client.recv_blocking() {
        let WsFrame::Binary(b) = frame else { continue };
        let msg = WebSocketMessage::decode(&b[..]).unwrap();
        if let Some(r) = msg.response {
            log.lock().unwrap().push(format!("{name} ack {}", r.id.unwrap()));
            continue;
        }
        let req = msg.request.unwrap();
        let (verb, path) = (req.verb.unwrap(), req.path.unwrap());
        log.lock().unwrap().push(format!("{name} {verb} {path}"));
        let body = match path.as_str() {
            p if p.starts_with("/v1/messages/") => br#"{"needsSync":false}"#.to_vec(),
            p if p.starts_with("/v2/keys/0") => keys(),
            p if p.starts_with("/v2/keys?") => br#"{"count":100,"pqCount":100}"#.to_vec(),
            _ => Vec::new(),
        };
        if path == format!("/v1/messages/{OWN}") {
            let request = WebSocketRequestMessage {
                verb: Some("PUT".into()),
                path: Some("/api/v1/queue/empty".into()),
                id: Some(7),
                ..Default::default()
            };
            let _ = send(WebSocketMessage {
                r#type: Some(Type::Request.into()),
                request: Some(request),
                ..Default::default()
            });
        }
        let response = WebSocketResponseMessage {
            id: req.id,
            status: Some(200),
            body: Some(body),
            ..Default::default()
        };
        let _ = send(WebSocketMessage {
            r#type: Some(Type::Response.into()),
            response: Some(response),
            ..Default::default()
        });
    }
}

async fn linked_store() -> PddbStore {
    let mut rng = rand::rng();
    let mut store = PddbStore::new_buffering(Arc::new(presage_store_pddb::MockBackend::new()));
    let registration = serde_json::json!({
        "signal_servers": "Production", "device_name": "test",
        "phone_number": serde_json::to_value(
            presage::libsignal_service::prelude::phonenumber::parse(None, "+15555550100").unwrap()).unwrap(),
        "uuid": OWN, "pni": "00000000-0000-4000-8000-000000000002",
        "password": "test", "device_id": 2, "registration_id": 1, "pni_registration_id": 2,
        "profile_key": BASE64_STANDARD.encode([0u8; 32]),
    });
    store.save_registration_data(&serde_json::from_str(&registration.to_string()).unwrap()).await.unwrap();
    store.set_aci_identity_key_pair(IdentityKeyPair::generate(&mut rng)).await.unwrap();
    store.set_pni_identity_key_pair(IdentityKeyPair::generate(&mut rng)).await.unwrap();
    store.upsert_profile_key(&PEER.parse().unwrap(), ProfileKey::create([1; 32])).await.unwrap();
    let (root, server, own) =
        (KeyPair::generate(&mut rng), KeyPair::generate(&mut rng), KeyPair::generate(&mut rng));
    let server_cert = ServerCertificate::new(1, server.public_key, &root.private_key, &mut rng).unwrap();
    let cert = SenderCertificate::new(
        OWN.into(),
        None,
        own.public_key,
        DeviceId::new(2).unwrap(),
        Timestamp::from_epoch_millis(4_000_000_000_000),
        server_cert,
        &server.private_key,
        &mut rng,
    )
    .unwrap();
    store.save_sender_certificate(&cert).await.unwrap();
    store
}

fn count(log: &Log, text: &str) -> usize { log.lock().unwrap().iter().filter(|l| l.contains(text)).count() }

async fn wait_for(log: &Log, text: &str, times: usize) {
    let end = Instant::now() + Duration::from_secs(30);
    while count(log, text) < times && Instant::now() < end {
        futures_timer::Delay::new(Duration::from_millis(10)).await;
    }
}

#[test]
fn a_frame_from_the_server_during_a_send_does_not_repeat_it() {
    thread::Builder::new().stack_size(8 * 1024 * 1024).spawn(two_sends).unwrap().join().unwrap();
}

fn two_sends() {
    let executor: &'static LocalExecutor<'static> = Box::leak(Box::new(LocalExecutor::new()));
    let log = Log::default();
    transport::set_http_client(Arc::new(FakeServer { log: log.clone() }));
    transport::set_task_spawner(Box::new(|task| executor.spawn(task).detach()));
    presage::set_executor(executor);

    block_on(executor.run(async {
        let store = linked_store().await;
        let manager = Manager::load_registered(store.clone()).await.unwrap();
        let (event_tx, events) = async_channel::bounded(16);
        let ops = spawn_manager_task(executor, manager, store, event_tx);
        ops.send(WorkerOp::StartReceive).await.unwrap();
        assert!(matches!(events.recv().await.unwrap(), Event::ReceiveStarted));
        wait_for(&log, "PUT /v1/accounts/attributes", 1).await;
        for timestamp in [1, 2] {
            let send = InnerSend { recipient: PEER.into(), body: "hi".into(), timestamp };
            ops.send(WorkerOp::Send(send)).await.unwrap();
            match events.recv().await.unwrap() {
                Event::SendComplete { timestamp: t } => assert_eq!(t, timestamp),
                other => panic!("unexpected event: {other:?}"),
            }
        }
        wait_for(&log, "ack 7", 2).await;
    }));

    println!("{}", log.lock().unwrap().join("\n"));
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 2, "two sends, two messages");
    assert_eq!(count(&log, "ack 7"), 2, "both frames are answered");
    assert_eq!(count(&log, "signed-in open"), 1, "one connection");
}
