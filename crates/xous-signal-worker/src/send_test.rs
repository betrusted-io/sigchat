use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_executor::LocalExecutor;
use base64::prelude::*;
use presage::libsignal_service::pre_keys::KyberPreKeyStoreExt;
use presage::libsignal_service::prelude::{ProfileKey, ProtobufMessage};
use presage::libsignal_service::profile_cipher::ProfileCipher;
use presage::libsignal_service::profile_name::ProfileName;
use presage::libsignal_service::proto::{
    Content, DataMessage, Envelope, GroupContextV2, SyncMessage, WebSocketMessage, WebSocketRequestMessage,
    WebSocketResponseMessage, envelope, sync_message, web_socket_message::Type,
};
use presage::libsignal_service::protocol::{
    DeviceId, GenericSignedPreKey, IdentityKeyPair, IdentityKeyStore, InMemSignalProtocolStore, KeyPair,
    KyberPreKeyRecord, KyberPreKeyStore, PreKeyBundle, PreKeySignalMessage, ProtocolAddress,
    SenderCertificate, ServerCertificate, SessionStore, SignedPreKeyRecord, SignedPreKeyStore, Timestamp,
    kem, message_decrypt_prekey, message_encrypt, process_prekey_bundle,
};
use presage::libsignal_service::transport::{
    self, BasicAuth, HeaderMap, HttpClient, HttpError, HttpRequest, HttpResponse, WebSocketChannels, WsFrame,
};
use presage::model::contacts::Contact;
use presage::store::{ContentsStore, StateStore, Store};
use presage_store_pddb::{KvBackend, MockBackend};

use super::*;
use crate::msgreq::{GateOutcome, PendingMsg, RequestStore, gate_decision};

const OWN: &str = "00000000-0000-4000-8000-000000000001";
const PEER: &str = "00000000-0000-4000-8000-000000000003";
const HANGS_UP: &str = "00000000-0000-4000-8000-000000000004";
const NO_PROFILE_KEY: &str = "00000000-0000-4000-8000-00000000000a";
const SILENT: &str = "00000000-0000-4000-8000-00000000000d";
const GROUP_CREDENTIALS: &str = "/v1/certificate/auth/group";
const PREKEY_COUNT: &str = "/v2/keys?identity=ACI";
const PROFILE_KEYS: &str = "signal.profile_keys";

type Log = Arc<Mutex<Vec<String>>>;
type Envelopes = Arc<Mutex<VecDeque<Vec<Vec<u8>>>>>;

struct FakeServer {
    log: Log,
    envelopes: Envelopes,
}

#[async_trait::async_trait(?Send)]
impl HttpClient for FakeServer {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.log.lock().unwrap().push(format!("http {} {}", request.method, request.url.path()));
        assert!(request.url.path() != GROUP_CREDENTIALS, "a group is fetched only to make the task panic");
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
        let (log, envelopes) = (self.log.clone(), self.envelopes.clone());
        let name = if auth.is_some() { "signed-in" } else { "anonymous" };
        log.lock().unwrap().push(format!("{name} open"));
        std::thread::spawn(move || serve(name, log, envelopes, from_client, to_client));
        Ok(WebSocketChannels { outgoing, incoming })
    }
}

async fn keys(phone: &mut InMemSignalProtocolStore) -> Vec<u8> {
    let identity = phone.get_identity_key_pair().await.unwrap();
    let signed = KeyPair::generate(&mut rand::rng());
    let sign = |b: &[u8]| identity.private_key().calculate_signature(b, &mut rand::rng()).unwrap();
    let b64 = |b: &[u8]| BASE64_STANDARD.encode(b);
    let kyber =
        KyberPreKeyRecord::generate(kem::KeyType::Kyber1024, 1.into(), identity.private_key()).unwrap();
    let (s, k) = (signed.public_key.serialize(), kyber.public_key().unwrap().serialize());
    let record = SignedPreKeyRecord::new(1.into(), Timestamp::from_epoch_millis(0), &signed, &sign(&s));
    phone.save_signed_pre_key(1.into(), &record).await.unwrap();
    phone.save_kyber_pre_key(1.into(), &kyber).await.unwrap();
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

async fn first_message(phone: &mut InMemSignalProtocolStore, to: &str, body: &[u8]) -> Option<DataMessage> {
    let body: serde_json::Value = serde_json::from_slice(body).unwrap();
    let message = &body["messages"][0];
    if message["type"] != 3 {
        return None;
    }
    let sealed = BASE64_STANDARD.decode(message["content"].as_str().unwrap()).unwrap();
    let mut text = message_decrypt_prekey(
        &PreKeySignalMessage::try_from(&sealed[..]).unwrap(),
        &ProtocolAddress::new(OWN.into(), DeviceId::new(2).unwrap()),
        &ProtocolAddress::new(to.into(), DeviceId::new(1).unwrap()),
        &mut phone.session_store,
        &mut phone.identity_store,
        &mut phone.pre_key_store,
        &phone.signed_pre_key_store,
        &mut phone.kyber_pre_key_store,
        &mut rand::rng(),
    )
    .await
    .unwrap();
    text.truncate(text.iter().rposition(|b| *b == 0x80).unwrap());
    Content::decode(&text[..]).unwrap().data_message
}

fn serve(
    name: &str,
    log: Log,
    envelopes: Envelopes,
    from_client: Receiver<WsFrame>,
    to_client: Sender<Result<WsFrame, HttpError>>,
) {
    let send = |m: WebSocketMessage| to_client.send_blocking(Ok(WsFrame::Binary(m.encode_to_vec())));
    let request = |id, path: &str, body| {
        let request = WebSocketRequestMessage {
            verb: Some("PUT".into()),
            path: Some(path.into()),
            id: Some(id),
            body,
            ..Default::default()
        };
        let _ = send(WebSocketMessage {
            r#type: Some(Type::Request.into()),
            request: Some(request),
            ..Default::default()
        });
    };
    let peer_profile = format!("/v1/profile/{PEER}/");
    let mut phone = InMemSignalProtocolStore::new(IdentityKeyPair::generate(&mut rand::rng()), 1).unwrap();
    let mut batch = if name == "signed-in" { envelopes.lock().unwrap().pop_front() } else { None };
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
        let hangs_up = format!("PUT /v1/messages/{HANGS_UP}");
        if path.ends_with(HANGS_UP) && count(&log, &hangs_up) == 1 {
            return;
        }
        if let Some(to) = path.strip_prefix("/v1/messages/") {
            let to = to.split('?').next().unwrap();
            if let Some(m) = block_on(first_message(&mut phone, to, &req.body.unwrap())) {
                let (timer, version) = (m.expire_timer, m.expire_timer_version);
                log.lock().unwrap().push(format!("to {to} timer {timer:?} version {version:?}"));
            }
        }
        if path == format!("/v1/messages/{SILENT}") {
            continue;
        }
        let body = match path.as_str() {
            p if p.starts_with("/v1/messages/") => br#"{"needsSync":false}"#.to_vec(),
            p if p.starts_with("/v2/keys/0") => block_on(keys(&mut phone)),
            p if p.starts_with("/v2/keys?") => br#"{"count":100,"pqCount":100}"#.to_vec(),
            p if p.starts_with(&peer_profile) => profile(),
            _ => Vec::new(),
        };
        if path == format!("/v1/messages/{OWN}") || path.starts_with(&peer_profile) {
            request(7, "/api/v1/queue/empty", None);
        }
        if path == PREKEY_COUNT {
            for envelope in batch.take().unwrap_or_default() {
                if envelope.is_empty() {
                    std::thread::sleep(Duration::from_millis(300));
                    return;
                }
                request(8, "/api/v1/message", Some(envelope));
            }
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

pub(super) async fn linked_store() -> PddbStore { linked_store_on(Arc::new(MockBackend::new())).await }

async fn linked_store_on(backend: Arc<dyn KvBackend>) -> PddbStore {
    let mut rng = rand::rng();
    let mut store = PddbStore::new_buffering(backend);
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

fn profile() -> Vec<u8> {
    let name = ProfileName { given_name: "Bill", family_name: None };
    let name = ProfileCipher::new(ProfileKey::create([1; 32])).encrypt_name(name, &mut rand::rng()).unwrap();
    serde_json::to_vec(&serde_json::json!({"name": BASE64_STANDARD.encode(name), "capabilities": {}}))
        .unwrap()
}

fn bill() -> presage::model::contacts::Contact {
    presage::model::contacts::Contact {
        uuid: PEER.parse().unwrap(),
        phone_number: Some("+390555550100".parse().unwrap()),
        name: "Bill".into(),
        verified: Default::default(),
        profile_key: vec![1; 32],
        expire_timer: 0,
        expire_timer_version: 2,
        inbox_position: 0,
        avatar: None,
    }
}

async fn message_from_peer(store: &PddbStore) -> Vec<u8> {
    let message = DataMessage {
        body: Some("hi".into()),
        timestamp: Some(1),
        profile_key: Some(vec![1; 32]),
        ..Default::default()
    };
    message_from(store, PEER, 1, Content { data_message: Some(message), ..Default::default() }).await
}

async fn message_from(store: &PddbStore, sender: &str, key_id: u32, content: Content) -> Vec<u8> {
    messages_from(store, sender, key_id, [content]).await.remove(0)
}

async fn messages_from<const N: usize>(
    store: &PddbStore,
    sender: &str,
    key_id: u32,
    contents: [Content; N],
) -> Vec<Vec<u8>> {
    let mut rng = rand::rng();
    let now = std::time::SystemTime::now();
    let mut own_keys = store.aci_protocol_store();
    let identity = own_keys.get_identity_key_pair().await.unwrap();
    let pair = KeyPair::generate(&mut rng);
    let signature =
        identity.private_key().calculate_signature(&pair.public_key.serialize(), &mut rng).unwrap();
    let signed = SignedPreKeyRecord::new(key_id.into(), Timestamp::from_epoch_millis(0), &pair, &signature);
    let kyber =
        KyberPreKeyRecord::generate(kem::KeyType::Kyber1024, key_id.into(), identity.private_key()).unwrap();
    own_keys.save_signed_pre_key(key_id.into(), &signed).await.unwrap();
    own_keys.save_kyber_pre_key(key_id.into(), &kyber).await.unwrap();
    let bundle = PreKeyBundle::new(
        1,
        DeviceId::new(2).unwrap(),
        None,
        key_id.into(),
        pair.public_key,
        signature.to_vec(),
        key_id.into(),
        kyber.public_key().unwrap(),
        kyber.signature().unwrap(),
        *identity.identity_key(),
    )
    .unwrap();

    let own = ProtocolAddress::new(OWN.into(), DeviceId::new(2).unwrap());
    let from = ProtocolAddress::new(sender.into(), DeviceId::new(1).unwrap());
    let sender_identity = if sender == OWN { identity } else { IdentityKeyPair::generate(&mut rng) };
    let mut keys = InMemSignalProtocolStore::new(sender_identity, 1).unwrap();
    let (sessions, identities) = (&mut keys.session_store, &mut keys.identity_store);
    process_prekey_bundle(&own, sessions, identities, &bundle, now, &mut rng).await.unwrap();
    let mut envelopes = Vec::new();
    for content in contents {
        let mut text = content.encode_to_vec();
        text.push(0x80);
        let sealed = message_encrypt(&text, &own, &from, sessions, identities, now, &mut rng).await.unwrap();
        let envelope = Envelope {
            r#type: Some(envelope::Type::PrekeyBundle.into()),
            source_service_id: Some(sender.into()),
            source_device: Some(1),
            destination_service_id: Some(OWN.into()),
            timestamp: Some(1),
            server_timestamp: Some(1),
            content: Some(sealed.serialize().to_vec()),
            ..Default::default()
        };
        envelopes.push(envelope.encode_to_vec());
    }
    envelopes
}

async fn group_message(store: &PddbStore, key_id: u32, master_key: Vec<u8>) -> Vec<u8> {
    let group = GroupContextV2 { master_key: Some(master_key), revision: Some(0), ..Default::default() };
    let message = DataMessage {
        body: Some("group".into()),
        timestamp: Some(1),
        group_v2: Some(group),
        ..Default::default()
    };
    message_from(store, PEER, key_id, Content { data_message: Some(message), ..Default::default() }).await
}

fn count(log: &Log, text: &str) -> usize { log.lock().unwrap().iter().filter(|l| l.contains(text)).count() }

async fn wait_for(log: &Log, text: &str, times: usize) {
    let end = Instant::now() + Duration::from_secs(30);
    while count(log, text) < times && Instant::now() < end {
        futures_timer::Delay::new(Duration::from_millis(10)).await;
    }
}

pub(super) async fn next_event(events: &Receiver<Event>) -> Event {
    let late = async {
        futures_timer::Delay::new(Duration::from_secs(30)).await;
        panic!("no event in 30 s")
    };
    futures_lite::future::or(async { events.recv().await.unwrap() }, late).await
}

async fn start(
    executor: &'static LocalExecutor<'static>,
    store: PddbStore,
    envelopes: Vec<Vec<Vec<u8>>>,
) -> (Log, Sender<WorkerOp>, Receiver<Event>) {
    let log = Log::default();
    let http = FakeServer { log: log.clone(), envelopes: Arc::new(Mutex::new(envelopes.into())) };
    let (ops, events) = start_on(executor, store, Arc::new(http), network_is_up).await;
    assert!(matches!(events.recv().await.unwrap(), Event::ReceiveStarted));
    (log, ops, events)
}

async fn start_on(
    executor: &'static LocalExecutor<'static>,
    store: PddbStore,
    http: Arc<dyn HttpClient + Send + Sync>,
    network_up: fn() -> bool,
) -> (Sender<WorkerOp>, Receiver<Event>) {
    transport::set_http_client(http);
    transport::set_task_spawner(Box::new(|task| executor.spawn(task).detach()));
    presage::set_executor(executor);
    let manager = Manager::load_registered(store.clone()).await.unwrap();
    let (event_tx, events) = async_channel::bounded(16);
    let ops = spawn_manager_task(executor, manager, store, network_up, event_tx);
    ops.send(WorkerOp::StartReceive).await.unwrap();
    (ops, events)
}

fn on_big_stack<F: Future<Output = ()> + 'static>(test: fn(&'static LocalExecutor<'static>) -> F) {
    let run = move || {
        let executor: &'static LocalExecutor<'static> = Box::leak(Box::new(LocalExecutor::new()));
        block_on(executor.run(test(executor)));
    };
    thread::Builder::new().stack_size(8 * 1024 * 1024).spawn(run).unwrap().join().unwrap();
}

#[test]
fn a_frame_from_the_server_during_a_send_does_not_repeat_it() { on_big_stack(two_sends); }

async fn two_sends(executor: &'static LocalExecutor<'static>) {
    let (log, ops, events) = start(executor, linked_store().await, vec![]).await;
    wait_for(&log, "GET /v2/keys?", 2).await;
    for timestamp in [1, 2] {
        let send = InnerSend { recipient: PEER.into(), body: "hi".into(), timestamp };
        ops.send(WorkerOp::Send(send)).await.unwrap();
        match events.recv().await.unwrap() {
            Event::SendComplete { timestamp: t } => assert_eq!(t, timestamp),
            other => panic!("unexpected event: {other:?}"),
        }
    }
    wait_for(&log, "ack 7", 2).await;

    println!("{}", log.lock().unwrap().join("\n"));
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 2, "two sends, two messages");
    assert_eq!(count(&log, "ack 7"), 2, "both frames are answered");
    assert_eq!(count(&log, "signed-in open"), 1, "one connection");
}

#[test]
fn a_send_is_tried_again_when_the_connection_closes() { on_big_stack(closed_connection); }

async fn closed_connection(executor: &'static LocalExecutor<'static>) {
    let mut store = linked_store().await;
    store.upsert_profile_key(&HANGS_UP.parse().unwrap(), ProfileKey::create([1; 32])).await.unwrap();
    let (log, ops, events) = start(executor, store, vec![]).await;
    let send = InnerSend { recipient: HANGS_UP.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendComplete { timestamp: 1 }), "unexpected event: {event:?}");

    println!("{}", log.lock().unwrap().join("\n"));
    assert_eq!(count(&log, &format!("PUT /v1/messages/{HANGS_UP}")), 2, "the closed one and the next");
}

#[test]
fn only_a_closed_websocket_counts_as_one() {
    type Error = presage::Error<presage_store_pddb::Error>;
    let closing = || ServiceError::WsClosing { reason: "test" };
    let network = || ServiceError::HttpTransport(HttpError::Network("Websocket closing: test".into()));
    assert!(websocket_closed(&Error::ServiceError(closing())));
    assert!(websocket_closed(&Error::from(MessageSenderError::ServiceError(closing()))));
    assert!(!websocket_closed(&Error::ServiceError(network())));
    assert!(!websocket_closed(&Error::from(MessageSenderError::ServiceError(network()))));
    assert!(!websocket_closed(&Error::Timeout));
}

#[cfg(feature = "timing-marks")]
#[test]
fn a_send_is_marked_when_taken_returned_and_saved() { on_big_stack(marked_send); }

#[cfg(feature = "timing-marks")]
async fn marked_send(executor: &'static LocalExecutor<'static>) {
    let (_log, ops, events) = start(executor, linked_store().await, vec![]).await;
    super::tests::log_this_thread();
    let send = InnerSend { recipient: PEER.into(), body: "hi".into(), timestamp: 1_700_000_000_001 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    assert!(matches!(next_event(&events).await, Event::SendComplete { .. }));
    super::tests::assert_marks(1_700_000_000_001, &["send-taken", "send-returned", "send-saved"]);
}

#[test]
fn a_frame_from_the_server_during_a_name_fetch_does_not_lose_the_name() { on_big_stack(one_name); }

async fn one_name(executor: &'static LocalExecutor<'static>) {
    let store = linked_store().await;
    let envelope = message_from_peer(&store).await;
    let (log, _ops, events) = start(executor, store, vec![vec![envelope]]).await;
    assert!(matches!(events.recv().await.unwrap(), Event::Message { sender_name: None, .. }));
    wait_for(&log, "ack 7", 2).await;

    println!("{}", log.lock().unwrap().join("\n"));
    match events.try_recv() {
        Ok(Event::ContactResolved { name, .. }) => assert_eq!(name, "Bill"),
        other => panic!("the name is lost: {other:?}"),
    }
    assert_eq!(count(&log, "signed-in open"), 1, "one connection");
}

#[test]
fn a_panic_does_not_end_receiving() { on_big_stack(two_panics); }

async fn two_panics(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(MockBackend::new());
    let store = linked_store_on(backend.clone()).await;
    let envelopes = vec![
        vec![group_message(&store, 2, vec![7; 32]).await],
        vec![group_message(&store, 3, vec![7; 32]).await],
        vec![message_from_peer(&store).await],
    ];
    let (_log, ops, events) = start(executor, store, envelopes).await;
    let send = |timestamp| WorkerOp::Send(InnerSend { recipient: PEER.into(), body: "hi".into(), timestamp });
    for seconds in [2, 4] {
        let text = format!("Signal stopped, starting it again in {seconds} s");
        assert!(matches!(next_event(&events).await, Event::ReceiveError(t) if t == text));
        assert!(stored_session(&backend).await, "what the task had read before it stopped is written");
        backend.delete_dict(SESSIONS).unwrap();
        ops.send(send(1)).await.unwrap();
        assert!(matches!(next_event(&events).await, Event::SendError { timestamp: Some(1), .. }));
        assert!(matches!(next_event(&events).await, Event::ReceiveStarted));
    }
    assert!(matches!(next_event(&events).await, Event::Message { body, .. } if body == "hi"));
    ops.send(send(2)).await.unwrap();
    loop {
        match next_event(&events).await {
            Event::ContactResolved { .. } => {}
            Event::SendComplete { timestamp } => break assert_eq!(timestamp, 2),
            other => panic!("unexpected event: {other:?}"),
        }
    }
}

#[test]
fn the_pause_before_a_restart_grows_to_a_limit() {
    let seconds: Vec<u64> = [1, 2, 8, 9, 100].iter().map(|n| restart_delay(*n).as_secs()).collect();
    assert_eq!(seconds, [2, 4, 256, 300, 300]);
}

#[test]
fn a_linked_device_leaves_the_account_settings_alone() { on_big_stack(no_attributes); }

async fn no_attributes(executor: &'static LocalExecutor<'static>) {
    let (log, _ops, _events) = start(executor, linked_store().await, vec![]).await;
    wait_for(&log, "GET /v2/keys?", 2).await;

    println!("{}", log.lock().unwrap().join("\n"));
    assert_eq!(count(&log, "GET /v2/keys?"), 2, "the prekeys are looked after");
    assert_eq!(count(&log, "/v1/accounts/attributes"), 0, "no account attributes");
}

#[test]
fn a_linked_device_answers_no_sync_request() { on_big_stack(sync_requests); }

async fn sync_requests(executor: &'static LocalExecutor<'static>) {
    use sync_message::request::Type::{Blocked, Contacts, Keys};

    let store = linked_store().await;
    let mut envelopes = Vec::new();
    for (key_id, kind) in [(2, Contacts), (3, Keys), (4, Blocked)] {
        let request = sync_message::Request { r#type: Some(kind.into()) };
        let sync = SyncMessage { request: Some(request), ..Default::default() };
        let content = Content { sync_message: Some(sync), ..Default::default() };
        envelopes.push(message_from(&store, OWN, key_id, content).await);
    }
    envelopes.push(message_from_peer(&store).await);
    let (log, _ops, events) = start(executor, store, vec![envelopes]).await;
    assert!(matches!(next_event(&events).await, Event::Message { .. }));
    assert!(matches!(next_event(&events).await, Event::ContactResolved { .. }));

    println!("{}", log.lock().unwrap().join("\n"));
    assert_eq!(count(&log, "attachments"), 0, "no contact list is uploaded");
    assert_eq!(count(&log, &format!("PUT /v1/messages/{OWN}")), 0, "nothing is sent to the other devices");
}

#[test]
fn a_new_session_is_written_once_when_the_stream_goes_quiet() { on_big_stack(quiet_stream); }

async fn quiet_stream(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(MockBackend::new());
    let store = linked_store_on(backend.clone()).await;
    let message = DataMessage { body: Some("hi".into()), timestamp: Some(1), ..Default::default() };
    let content = Content { data_message: Some(message), ..Default::default() };
    let envelope = message_from(&store, PEER, 1, content).await;
    let (log, _ops, events) = start(executor, store, vec![vec![envelope]]).await;
    assert!(matches!(next_event(&events).await, Event::Message { .. }));

    let end = Instant::now() + Duration::from_secs(10);
    while backend.list_keys(SESSIONS).unwrap().is_empty() && Instant::now() < end {
        futures_timer::Delay::new(Duration::from_millis(10)).await;
    }
    assert_eq!(count(&log, "ack 7"), 0, "the server never said that the queue is empty");
    assert_eq!(backend.list_keys(SESSIONS).unwrap(), [PEER], "the session is in storage");

    backend.delete_dict(SESSIONS).unwrap();
    futures_timer::Delay::new(Duration::from_millis(2500)).await;
    assert!(backend.list_keys(SESSIONS).unwrap().is_empty(), "an unchanged session is not written again");
}

#[test]
fn a_message_has_the_time_of_its_sender() { on_big_stack(time_of_a_message); }

async fn time_of_a_message(executor: &'static LocalExecutor<'static>) {
    let store = linked_store().await;
    let mut envelope = Envelope::decode(&message_from_peer(&store).await[..]).unwrap();
    envelope.timestamp = Some(5);
    envelope.server_timestamp = Some(6);
    let (_log, _ops, events) = start(executor, store, vec![vec![envelope.encode_to_vec()]]).await;
    match next_event(&events).await {
        Event::Message { timestamp, .. } => assert_eq!(timestamp, 5),
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn a_bad_group_key_is_refused_without_a_panic() { on_big_stack(bad_group_key); }

async fn bad_group_key(executor: &'static LocalExecutor<'static>) {
    let store = linked_store().await;
    let envelopes = vec![group_message(&store, 2, vec![7]).await, message_from_peer(&store).await];
    let (log, _ops, events) = start(executor, store, vec![envelopes]).await;
    for expected in ["group", "hi"] {
        match next_event(&events).await {
            Event::Message { body, .. } => assert_eq!(body, expected),
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert_eq!(count(&log, "signed-in open"), 1, "one connection");
}

#[test]
fn a_linked_device_downloads_no_sticker_pack() { on_big_stack(sticker_pack); }

async fn sticker_pack(executor: &'static LocalExecutor<'static>) {
    let store = linked_store().await;
    let install = sync_message::StickerPackOperation {
        pack_id: Some(vec![1; 16]),
        pack_key: Some(vec![1; 32]),
        r#type: Some(sync_message::sticker_pack_operation::Type::Install.into()),
    };
    let sync = SyncMessage { sticker_pack_operation: vec![install], ..Default::default() };
    let content = Content { sync_message: Some(sync), ..Default::default() };
    let envelopes = vec![message_from(&store, OWN, 2, content).await, message_from_peer(&store).await];
    let (log, _ops, events) = start(executor, store, vec![envelopes]).await;
    assert!(matches!(next_event(&events).await, Event::Message { .. }));
    assert!(matches!(next_event(&events).await, Event::ContactResolved { .. }));

    println!("{}", log.lock().unwrap().join("\n"));
    assert_eq!(count(&log, "/stickers/"), 0, "no pack is requested");
}

#[test]
fn a_logout_in_the_pause_after_a_panic_is_answered() { on_big_stack(logout_in_the_pause); }

async fn logout_in_the_pause(_: &'static LocalExecutor<'static>) {
    let store = linked_store().await;
    let envelopes = vec![vec![group_message(&store, 2, vec![7; 32]).await]];
    let (cmds, cmd_rx) = async_channel::bounded(16);
    let (event_tx, events) = async_channel::bounded(16);
    let http =
        Arc::new(FakeServer { log: Log::default(), envelopes: Arc::new(Mutex::new(envelopes.into())) });
    let run = move || worker_main(store, http, network_is_up, cmd_rx, event_tx);
    let worker = std::thread::Builder::new().stack_size(8 * 1024 * 1024).spawn(run).unwrap();
    assert!(matches!(next_event(&events).await, Event::LinkComplete { .. }));
    cmds.send(Cmd::StartReceive).await.unwrap();
    loop {
        match next_event(&events).await {
            Event::ReceiveError(t) if t.starts_with("Signal stopped") => break,
            Event::ReceiveStarted => {}
            other => panic!("unexpected event: {other:?}"),
        }
    }
    let asked = Instant::now();
    cmds.send(Cmd::Logout).await.unwrap();
    assert!(matches!(next_event(&events).await, Event::LoggedOut));
    worker.join().unwrap();
    assert!(asked.elapsed() < Duration::from_secs(1), "the pause was waited for");
}

#[test]
fn a_copy_from_the_phone_names_its_recipient_in_the_binary_field() { on_big_stack(copy_from_the_phone); }

async fn copy_from_the_phone(executor: &'static LocalExecutor<'static>) {
    let store = linked_store().await;
    let message =
        DataMessage { body: Some("from my phone".into()), timestamp: Some(1), ..Default::default() };
    let sent = sync_message::Sent {
        destination_service_id: None,
        destination_service_id_binary: Some(
            PEER.parse::<presage::libsignal_service::prelude::Uuid>().unwrap().into_bytes().to_vec(),
        ),
        timestamp: Some(1),
        message: Some(message),
        ..Default::default()
    };
    let sync = SyncMessage { sent: Some(sent), ..Default::default() };
    let content = Content { sync_message: Some(sync), ..Default::default() };
    let envelopes = vec![message_from(&store, OWN, 2, content).await, message_from_peer(&store).await];
    let (_log, _ops, events) = start(executor, store, vec![envelopes]).await;
    match next_event(&events).await {
        Event::Message { sender, body, outgoing, group_master_key, .. } => {
            assert_eq!((sender.as_str(), body.as_str(), outgoing), (PEER, "from my phone", true));
            assert_eq!(group_master_key, None);
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn the_numbers_of_the_account_and_of_a_sender_are_plain() { on_big_stack(plain_numbers); }

async fn plain_numbers(_: &'static LocalExecutor<'static>) {
    let mut store = linked_store().await;
    store.save_contact(&bill()).await.unwrap();
    let messages = vec![vec![message_from_peer(&store).await]];
    let envelopes = Arc::new(Mutex::new(messages.into()));
    let http = Arc::new(FakeServer { log: Log::default(), envelopes });
    let (cmds, cmd_rx) = async_channel::bounded(16);
    let (event_tx, events) = async_channel::bounded(16);
    let run = move || worker_main(store, http, network_is_up, cmd_rx, event_tx);
    let worker = std::thread::Builder::new().stack_size(8 * 1024 * 1024).spawn(run).unwrap();
    match next_event(&events).await {
        Event::LinkComplete { phone, .. } => assert_eq!(phone, "+15555550100"),
        other => panic!("unexpected event: {other:?}"),
    }
    cmds.send(Cmd::StartReceive).await.unwrap();
    assert!(matches!(next_event(&events).await, Event::ReceiveStarted));
    match next_event(&events).await {
        Event::Message { sender_phone, .. } => assert_eq!(sender_phone.as_deref(), Some("+390555550100")),
        other => panic!("unexpected event: {other:?}"),
    }
    cmds.send(Cmd::Logout).await.unwrap();
    while !matches!(next_event(&events).await, Event::LoggedOut) {}
    worker.join().unwrap();
}

struct Unreachable {
    server: FakeServer,
    reachable: fn() -> bool,
}

#[async_trait::async_trait(?Send)]
impl HttpClient for Unreachable {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.server.execute(request).await
    }

    async fn connect_websocket(
        &self,
        url: url::Url,
        headers: HeaderMap,
        auth: Option<BasicAuth>,
    ) -> Result<WebSocketChannels, HttpError> {
        if !(self.reachable)() {
            self.server.log.lock().unwrap().push("no connection".into());
            return Err(HttpError::Network("DNS failure".into()));
        }
        self.server.connect_websocket(url, headers, auth).await
    }
}

fn unreachable(reachable: fn() -> bool) -> (Log, Arc<Unreachable>) {
    let log = Log::default();
    let server = FakeServer { log: log.clone(), envelopes: Default::default() };
    (log, Arc::new(Unreachable { server, reachable }))
}

#[test]
fn a_start_before_the_network_connects_when_it_comes_up() { on_big_stack(network_comes_up); }

async fn network_comes_up(executor: &'static LocalExecutor<'static>) {
    static UP: AtomicBool = AtomicBool::new(false);
    let up = || UP.load(Ordering::Relaxed);
    let (log, http) = unreachable(up);
    let (_ops, events) = start_on(executor, linked_store().await, http, up).await;
    wait_for(&log, "no connection", 4).await;
    assert!(events.is_empty(), "nothing is said while the network is not up yet");

    UP.store(true, Ordering::Relaxed);
    let came_up = Instant::now();
    assert!(matches!(next_event(&events).await, Event::ReceiveStarted));
    assert!(came_up.elapsed() < Duration::from_secs(2), "the pause of 3.4 s was waited out");
}

#[test]
fn a_failure_with_the_network_up_is_told_and_waits_its_pause() { on_big_stack(server_unreachable); }

async fn server_unreachable(executor: &'static LocalExecutor<'static>) {
    let (log, http) = unreachable(|| false);
    let (_ops, events) = start_on(executor, linked_store().await, http, network_is_up).await;
    assert!(matches!(next_event(&events).await, Event::ReceiveError(t) if t == NOT_CONNECTED));
    let started = Instant::now();
    wait_for(&log, "no connection", 3).await;
    assert!(started.elapsed() > Duration::from_millis(2400), "1 s and 1.5 s between the tries");
    assert!(events.is_empty(), "it is told once");
}

#[test]
fn a_failure_after_the_network_came_up_is_told() { on_big_stack(network_up_server_unreachable); }

async fn network_up_server_unreachable(executor: &'static LocalExecutor<'static>) {
    static UP: AtomicBool = AtomicBool::new(false);
    let (log, http) = unreachable(|| false);
    let (_ops, events) = start_on(executor, linked_store().await, http, || UP.load(Ordering::Relaxed)).await;
    wait_for(&log, "no connection", 3).await;
    assert!(events.is_empty(), "nothing is said while the network is not up yet");
    UP.store(true, Ordering::Relaxed);
    assert!(matches!(next_event(&events).await, Event::ReceiveError(t) if t == NOT_CONNECTED));
}

#[test]
fn a_network_that_comes_up_unseen_does_not_hide_the_failure() { on_big_stack(network_up_unseen); }

async fn network_up_unseen(executor: &'static LocalExecutor<'static>) {
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    let up = || ASKED.fetch_add(1, Ordering::Relaxed) >= 3;
    let (log, http) = unreachable(|| false);
    let (_ops, events) = start_on(executor, linked_store().await, http, up).await;
    assert!(matches!(next_event(&events).await, Event::ReceiveError(t) if t == NOT_CONNECTED));
    assert_eq!(count(&log, "no connection"), 2, "a try without the network and one with it");
}

#[test]
fn without_a_network_the_ninth_failure_is_told() {
    let told_at = |told, offline| (1..=20).find(|n| tells_failure(told, offline, *n));
    assert_eq!(told_at(Told::Nothing, true), Some(9));
    assert_eq!(told_at(Told::Nothing, false), Some(1));
    assert_eq!(told_at(Told::Connected, true), Some(1), "a lost connection is told at once");
    assert_eq!(told_at(Told::Trouble, true), None, "it is told once");
    assert_eq!(told_at(Told::Trouble, false), None);
}

const PNI_KYBER: &str = "signal.protocol.pni.kyber_prekey";

#[derive(Debug, Default)]
struct CountsKyberReads {
    records: MockBackend,
    reads: Mutex<usize>,
    tails: Mutex<usize>,
    pni_lists: Mutex<usize>,
}

impl KvBackend for CountsKyberReads {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, presage_store_pddb::Error> {
        if dict.ends_with(".kyber_prekey") {
            *self.reads.lock().unwrap() += 1;
        }
        self.records.get(dict, key)
    }

    fn get_tail(
        &self,
        dict: &str,
        key: &str,
        len: usize,
    ) -> Result<Option<Vec<u8>>, presage_store_pddb::Error> {
        *self.tails.lock().unwrap() += 1;
        self.records.get_tail(dict, key, len)
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), presage_store_pddb::Error> {
        self.records.put(dict, key, value)
    }

    fn delete(&self, dict: &str, key: &str) -> Result<(), presage_store_pddb::Error> {
        self.records.delete(dict, key)
    }

    fn delete_dict(&self, dict: &str) -> Result<(), presage_store_pddb::Error> {
        self.records.delete_dict(dict)
    }

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, presage_store_pddb::Error> {
        if dict == PNI_KYBER {
            *self.pni_lists.lock().unwrap() += 1;
        }
        self.records.list_keys(dict)
    }
}

#[test]
fn the_check_of_the_prekeys_reads_two_kyber_keys_whole() { on_big_stack(prekey_reads); }

async fn prekey_reads(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(CountsKyberReads::default());
    let linked = linked_store_on(backend.clone()).await;
    let mut rng = rand::rng();
    for (mut keys, total) in [(linked.aci_protocol_store(), 25), (linked.pni_protocol_store(), 26)] {
        let identity = keys.get_identity_key_pair().await.unwrap();
        let pair = KeyPair::generate(&mut rng);
        let signature =
            identity.private_key().calculate_signature(&pair.public_key.serialize(), &mut rng).unwrap();
        let signed = SignedPreKeyRecord::new(1.into(), Timestamp::from_epoch_millis(0), &pair, &signature);
        keys.save_signed_pre_key(1.into(), &signed).await.unwrap();
        for id in 1..=total {
            let key = KyberPreKeyRecord::generate(kem::KeyType::Kyber1024, id.into(), identity.private_key())
                .unwrap();
            if id == total {
                keys.store_last_resort_kyber_pre_key(id.into(), &key).await.unwrap();
            } else {
                keys.save_kyber_pre_key(id.into(), &key).await.unwrap();
            }
        }
    }

    let restarted = PddbStore::new_buffering(backend.clone());
    for expected in [(4, 51), (2, 0)] {
        *backend.reads.lock().unwrap() = 0;
        *backend.tails.lock().unwrap() = 0;
        *backend.pni_lists.lock().unwrap() = 0;
        let (log, _ops, _events) = start(executor, restarted.clone(), vec![]).await;
        let end = Instant::now() + Duration::from_secs(30);
        while *backend.pni_lists.lock().unwrap() < 3 && Instant::now() < end {
            futures_timer::Delay::new(Duration::from_millis(10)).await;
        }
        println!("{}", log.lock().unwrap().join("\n"));
        assert_eq!(*backend.pni_lists.lock().unwrap(), 3, "the check asks three times, for the PNI last");
        assert_eq!(count(&log, "PUT /v2/keys"), 0, "no new keys are uploaded");
        assert_eq!((*backend.reads.lock().unwrap(), *backend.tails.lock().unwrap()), expected);
    }
}

const SESSIONS: &str = "signal.protocol.aci.session";

async fn stored_session(backend: &Arc<MockBackend>) -> bool {
    let peer = ProtocolAddress::new(PEER.into(), DeviceId::new(1).unwrap());
    PddbStore::new(backend.clone()).aci_protocol_store().load_session(&peer).await.unwrap().is_some()
}

async fn send_completes(ops: &Sender<WorkerOp>, events: &Receiver<Event>) {
    let send = InnerSend { recipient: PEER.into(), body: "hi".into(), timestamp: 2 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    loop {
        match next_event(events).await {
            Event::ContactResolved { .. } => {}
            Event::SendComplete { timestamp } => break assert_eq!(timestamp, 2),
            other => panic!("unexpected event: {other:?}"),
        }
    }
}

#[derive(Debug, Default)]
struct RefusesFirstSession {
    records: MockBackend,
    session_puts: Mutex<usize>,
}

impl KvBackend for RefusesFirstSession {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, presage_store_pddb::Error> {
        self.records.get(dict, key)
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), presage_store_pddb::Error> {
        if dict == SESSIONS {
            let mut puts = self.session_puts.lock().unwrap();
            *puts += 1;
            if *puts == 1 {
                return Err(presage_store_pddb::Error::Backend("refused".into()));
            }
        }
        self.records.put(dict, key, value)
    }

    fn delete(&self, dict: &str, key: &str) -> Result<(), presage_store_pddb::Error> {
        self.records.delete(dict, key)
    }

    fn delete_dict(&self, dict: &str) -> Result<(), presage_store_pddb::Error> {
        self.records.delete_dict(dict)
    }

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, presage_store_pddb::Error> {
        self.records.list_keys(dict)
    }
}

#[test]
fn a_failed_save_after_a_send_is_tried_again() { on_big_stack(save_tried_again); }

async fn save_tried_again(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(RefusesFirstSession::default());
    let store = linked_store_on(backend.clone()).await;
    let (log, ops, events) = start(executor, store.clone(), vec![]).await;
    send_completes(&ops, &events).await;

    let end = Instant::now() + Duration::from_secs(10);
    while backend.list_keys(SESSIONS).unwrap().len() < 2 && Instant::now() < end {
        futures_timer::Delay::new(Duration::from_millis(10)).await;
    }
    assert_eq!(*backend.session_puts.lock().unwrap(), 3, "one refused, then both sessions");
    let restarted = PddbStore::new(backend.clone());
    for name in [OWN, PEER] {
        let address = ProtocolAddress::new(name.into(), DeviceId::new(1).unwrap());
        let sent = store.aci_protocol_store().load_session(&address).await.unwrap().unwrap();
        let stored = restarted.aci_protocol_store().load_session(&address).await.unwrap();
        let stored = stored.expect("the session is in storage");
        assert_eq!(stored.serialize().unwrap(), sent.serialize().unwrap(), "{name}");
    }
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 1, "the message is not sent again");
}

#[derive(Debug, Default)]
struct RefusesSessions {
    records: MockBackend,
    events: Mutex<Option<Receiver<Event>>>,
    events_at_put: Mutex<Vec<usize>>,
}

impl KvBackend for RefusesSessions {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, presage_store_pddb::Error> {
        self.records.get(dict, key)
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), presage_store_pddb::Error> {
        if dict != SESSIONS {
            return self.records.put(dict, key, value);
        }
        let waiting = self.events.lock().unwrap().as_ref().unwrap().len();
        self.events_at_put.lock().unwrap().push(waiting);
        Err(presage_store_pddb::Error::Backend("refused".into()))
    }

    fn delete(&self, dict: &str, key: &str) -> Result<(), presage_store_pddb::Error> {
        self.records.delete(dict, key)
    }

    fn delete_dict(&self, dict: &str) -> Result<(), presage_store_pddb::Error> {
        self.records.delete_dict(dict)
    }

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, presage_store_pddb::Error> {
        self.records.list_keys(dict)
    }
}

#[test]
fn a_message_is_sent_before_its_session_is_saved() { on_big_stack(sent_before_saved); }

async fn sent_before_saved(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(RefusesSessions::default());
    let store = linked_store_on(backend.clone()).await;
    let (log, ops, events) = start(executor, store, vec![]).await;
    *backend.events.lock().unwrap() = Some(events.clone());
    send_completes(&ops, &events).await;
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 1, "the server has the message");
    let at_put = backend.events_at_put.lock().unwrap().clone();
    assert!(at_put.starts_with(&[1, 1]), "both saves find the event waiting: {at_put:?}");
    assert!(events.is_empty(), "neither a failed save nor its retry reports anything");
}

#[test]
fn a_new_first_message_replaces_a_damaged_session() { on_big_stack(damaged_session_receive); }

async fn damaged_session_receive(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(MockBackend::new());
    let store = linked_store_on(backend.clone()).await;
    let envelope = message_from_peer(&store).await;
    backend.put(SESSIONS, PEER, &[]).unwrap();
    let (_log, ops, events) = start(executor, store, vec![vec![envelope]]).await;
    assert!(matches!(next_event(&events).await, Event::Message { body, .. } if body == "hi"));
    send_completes(&ops, &events).await;
    assert!(stored_session(&backend).await);
}

#[test]
fn a_send_replaces_a_damaged_session() { on_big_stack(damaged_session_send); }

async fn damaged_session_send(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(MockBackend::new());
    let store = linked_store_on(backend.clone()).await;
    backend.put(SESSIONS, PEER, &[1, 2, 3]).unwrap();
    let (log, ops, events) = start(executor, store, vec![]).await;
    send_completes(&ops, &events).await;
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 1);
    assert!(stored_session(&backend).await);
}

#[derive(Debug, Clone, Copy)]
enum Damage {
    Cut,
    Page,
}

#[derive(Debug, Default)]
struct DamagedPage {
    records: MockBackend,
    damaged: Mutex<Option<(String, String)>>,
}

impl KvBackend for DamagedPage {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, presage_store_pddb::Error> {
        let damaged = self.damaged.lock().unwrap();
        if damaged.as_ref().is_some_and(|(d, k)| (d.as_str(), k.as_str()) == (dict, key)) {
            return Err(presage_store_pddb::Error::Unreadable("damaged page".into()));
        }
        self.records.get(dict, key)
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), presage_store_pddb::Error> {
        self.records.put(dict, key, value)
    }

    fn delete(&self, dict: &str, key: &str) -> Result<(), presage_store_pddb::Error> {
        self.records.delete(dict, key)
    }

    fn delete_dict(&self, dict: &str) -> Result<(), presage_store_pddb::Error> {
        self.records.delete_dict(dict)
    }

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, presage_store_pddb::Error> {
        self.records.list_keys(dict)
    }
}

const SIGNED_PREKEYS: &str = "signal.protocol.aci.signed_prekey";
const KYBER_PREKEYS: &str = "signal.protocol.aci.kyber_prekey";

#[test]
fn a_damaged_signed_prekey_is_replaced() {
    on_big_stack(|e| damaged_prekey(e, SIGNED_PREKEYS, "50", Damage::Cut, 1));
}

#[test]
fn a_damaged_last_resort_prekey_is_replaced() {
    on_big_stack(|e| damaged_prekey(e, KYBER_PREKEYS, "60", Damage::Cut, 1));
}

#[test]
fn a_damaged_one_time_kyber_prekey_is_passed_over() {
    on_big_stack(|e| damaged_prekey(e, KYBER_PREKEYS, "59", Damage::Cut, 0));
}

#[test]
fn a_last_resort_prekey_on_a_damaged_page_is_replaced() {
    on_big_stack(|e| damaged_prekey(e, KYBER_PREKEYS, "60", Damage::Page, 1));
}

#[test]
fn a_one_time_kyber_prekey_on_a_damaged_page_is_passed_over() {
    on_big_stack(|e| damaged_prekey(e, KYBER_PREKEYS, "59", Damage::Page, 0));
}

async fn damaged_prekey(
    executor: &'static LocalExecutor<'static>,
    dict: &str,
    key: &str,
    damage: Damage,
    uploads: usize,
) {
    use presage::libsignal_service::pre_keys::{KyberPreKeyStoreExt, PreKeysStore};

    let mut rng = rand::rng();
    let backend = Arc::new(DamagedPage::default());
    let store = linked_store_on(backend.clone()).await;
    let mut keys = store.aci_protocol_store();
    let identity = keys.get_identity_key_pair().await.unwrap();
    let pair = KeyPair::generate(&mut rng);
    let signature =
        identity.private_key().calculate_signature(&pair.public_key.serialize(), &mut rng).unwrap();
    let signed = SignedPreKeyRecord::new(50.into(), Timestamp::from_epoch_millis(0), &pair, &signature);
    let kyber = |id: u32| {
        KyberPreKeyRecord::generate(kem::KeyType::Kyber1024, id.into(), identity.private_key()).unwrap()
    };
    keys.save_signed_pre_key(50.into(), &signed).await.unwrap();
    keys.save_kyber_pre_key(59.into(), &kyber(59)).await.unwrap();
    keys.store_last_resort_kyber_pre_key(60.into(), &kyber(60)).await.unwrap();
    match damage {
        Damage::Cut => {
            let whole = backend.get(dict, key).unwrap().unwrap();
            backend.put(dict, key, &whole[..whole.len() / 4]).unwrap();
        }
        Damage::Page => *backend.damaged.lock().unwrap() = Some((dict.into(), key.into())),
    }

    let restarted = PddbStore::new_buffering(backend.clone());
    let (log, _ops, _events) = start(executor, restarted.clone(), vec![]).await;
    wait_for(&log, "PUT /v2/keys?identity=PNI", 1).await;

    println!("{}", log.lock().unwrap().join("\n"));
    assert_eq!(count(&log, "PUT /v2/keys?identity=PNI"), 1, "the other identity has its turn");
    assert_eq!(count(&log, "PUT /v2/keys?identity=ACI"), uploads, "uploads for the account");
    let keys = restarted.aci_protocol_store();
    assert!(keys.signed_prekey_id().await.unwrap().is_some());
    assert!(keys.last_resort_kyber_prekey_id().await.unwrap().is_some());
}

#[test]
fn an_account_with_a_damaged_certificate_loads() { on_big_stack(damaged_certificate); }

async fn damaged_certificate(_: &'static LocalExecutor<'static>) {
    let backend = Arc::new(MockBackend::new());
    let store = linked_store_on(backend.clone()).await;
    backend.put("signal.state", "sender_certificate", &[]).unwrap();
    assert!(Manager::load_registered(store).await.is_ok());
}

#[test]
fn a_deleted_request_leaves_only_the_keys_of_the_encryption() { on_big_stack(deleted_request); }

async fn deleted_request(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(MockBackend::new());
    let store = linked_store_on(backend.clone()).await;
    backend.delete_dict(PROFILE_KEYS).unwrap();
    let text = |body: &str| DataMessage {
        body: Some(body.into()),
        timestamp: Some(1),
        profile_key: Some(vec![1; 32]),
        ..Default::default()
    };
    let contents = ["hi", "hi again"].map(|b| Content { data_message: Some(text(b)), ..Default::default() });
    let envelopes = messages_from(&store, PEER, 1, contents).await;
    let peer = PEER.parse().unwrap();
    let count = |dict: &str| backend.list_keys(dict).unwrap().len();
    let of_sender = || ["contacts", "profile_keys", "profiles"].map(|d| count(&format!("signal.{d}")));

    for (envelope, expected) in envelopes.into_iter().zip(["hi", "hi again"]) {
        let restarted = PddbStore::new_buffering(backend.clone());
        let (_log, _ops, events) = start(executor, restarted, vec![vec![envelope]]).await;
        let mut requests = RequestStore::new(backend.clone());
        match next_event(&events).await {
            Event::Message { sender, body, timestamp, .. } => {
                assert_eq!((sender.as_str(), body.as_str()), (PEER, expected));
                assert_eq!(gate_decision(requests.state(peer), false), GateOutcome::GatePending);
                let msg = PendingMsg { sender: peer, author_label: sender, body, timestamp, group: false };
                requests.buffer_pending(peer, msg, None);
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(matches!(next_event(&events).await, Event::ContactResolved { name, .. } if name == "Bill"));
        let end = Instant::now() + Duration::from_secs(10);
        while count(SESSIONS) == 0 && Instant::now() < end {
            futures_timer::Delay::new(Duration::from_millis(10)).await;
        }
        assert_eq!(of_sender(), [1, 1, 1], "what the message brought in");

        requests.reject(peer);
        assert_eq!(of_sender(), [0, 0, 0]);
        assert_eq!(backend.list_keys(SESSIONS).unwrap(), [PEER]);
        assert_eq!(backend.list_keys("signal.protocol.aci.identity").unwrap(), [format!("{PEER}.1")]);
        assert_eq!(format!("{backend:?}").matches(PEER).count(), 2, "no other record names the sender");
    }
}

#[derive(Debug, Default)]
struct StopsBeforeSession {
    records: Arc<MockBackend>,
    stopped: Mutex<bool>,
}

impl StopsBeforeSession {
    fn change(
        &self,
        write: impl FnOnce(&MockBackend) -> Result<(), presage_store_pddb::Error>,
    ) -> Result<(), presage_store_pddb::Error> {
        if *self.stopped.lock().unwrap() {
            return Err(presage_store_pddb::Error::Backend("stopped".into()));
        }
        write(&self.records)
    }
}

impl KvBackend for StopsBeforeSession {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, presage_store_pddb::Error> {
        self.records.get(dict, key)
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), presage_store_pddb::Error> {
        if dict == SESSIONS {
            *self.stopped.lock().unwrap() = true;
        }
        self.change(|records| records.put(dict, key, value))
    }

    fn delete(&self, dict: &str, key: &str) -> Result<(), presage_store_pddb::Error> {
        self.change(|records| records.delete(dict, key))
    }

    fn delete_dict(&self, dict: &str) -> Result<(), presage_store_pddb::Error> {
        self.change(|records| records.delete_dict(dict))
    }

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, presage_store_pddb::Error> {
        self.records.list_keys(dict)
    }
}

#[test]
fn a_session_is_written_when_the_connection_ends() { on_big_stack(connection_ends); }

async fn connection_ends(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(MockBackend::new());
    let store = linked_store_on(backend.clone()).await;
    let envelope = message_from(&store, PEER, 1, text_message("hi")).await;
    let (_log, _ops, events) = start(executor, store, vec![vec![envelope, Vec::new()]]).await;
    assert_eq!(next_text(&events).await, "hi");
    assert!(matches!(next_event(&events).await, Event::ReceiveError(t) if t == CONNECTION_ENDED));
    assert!(stored_session(&backend).await, "the session is in storage before the next connection");
}

const OTHER: &str = "00000000-0000-4000-8000-000000000004";

fn text_message(body: &str) -> Content {
    let message = DataMessage { body: Some(body.into()), timestamp: Some(1), ..Default::default() };
    Content { data_message: Some(message), ..Default::default() }
}

async fn next_text(events: &Receiver<Event>) -> String {
    loop {
        match next_event(events).await {
            Event::Message { body, .. } => return body,
            Event::ContactResolved { .. } => {}
            other => panic!("unexpected event: {other:?}"),
        }
    }
}

async fn stop_after_ack(
    executor: &'static LocalExecutor<'static>,
    records: &Arc<MockBackend>,
    envelope: Vec<u8>,
    expected: &str,
) {
    let backend = Arc::new(StopsBeforeSession { records: records.clone(), ..Default::default() });
    let store = PddbStore::new_buffering(backend.clone());
    let (log, _ops, events) = start(executor, store, vec![vec![envelope]]).await;
    assert_eq!(next_text(&events).await, expected);
    let end = Instant::now() + Duration::from_secs(30);
    while !*backend.stopped.lock().unwrap() && Instant::now() < end {
        futures_timer::Delay::new(Duration::from_millis(10)).await;
    }
    assert!(*backend.stopped.lock().unwrap(), "the worker was about to write the session");
    assert_eq!(count(&log, "ack 8"), 1, "the server had its answer before the stop");
}

#[test]
fn a_stop_before_a_new_session_is_written_loses_no_message() { on_big_stack(stop_in_new_session); }

async fn stop_in_new_session(executor: &'static LocalExecutor<'static>) {
    let records = Arc::new(MockBackend::new());
    let store = linked_store_on(records.clone()).await;
    let [first, second] =
        messages_from(&store, PEER, 1, ["first", "second"].map(text_message)).await.try_into().unwrap();
    let last = message_from(&store, OTHER, 2, text_message("from another")).await;
    stop_after_ack(executor, &records, first.clone(), "first").await;
    assert!(records.list_keys(SESSIONS).unwrap().is_empty(), "the session is lost");
    assert!(records.get("signal.protocol.aci.kyber_prekey", "1").unwrap().is_some(), "its prekey is not");

    let restarted = PddbStore::new_buffering(records.clone());
    let envelopes = vec![first.clone(), second, first, last];
    let (_log, _ops, events) = start(executor, restarted, vec![envelopes]).await;
    assert_eq!(next_text(&events).await, "first", "sent again, it can be read");
    assert_eq!(next_text(&events).await, "second");
    assert_eq!(next_text(&events).await, "from another", "a message that was read is not shown twice");
}

#[test]
fn a_stop_before_a_known_session_is_written_loses_no_message() { on_big_stack(stop_in_known_session); }

async fn stop_in_known_session(executor: &'static LocalExecutor<'static>) {
    let records = Arc::new(MockBackend::new());
    let store = linked_store_on(records.clone()).await;
    let contents = ["first", "second", "third"].map(text_message);
    let [first, second, third] = messages_from(&store, PEER, 1, contents).await.try_into().unwrap();
    let (_log, _ops, events) = start(executor, store, vec![vec![first]]).await;
    assert_eq!(next_text(&events).await, "first");
    let end = Instant::now() + Duration::from_secs(30);
    while records.list_keys(SESSIONS).unwrap().is_empty() && Instant::now() < end {
        futures_timer::Delay::new(Duration::from_millis(10)).await;
    }
    let before = records.get(SESSIONS, PEER).unwrap().expect("the session is in storage");
    stop_after_ack(executor, &records, second.clone(), "second").await;
    assert!(records.get(SESSIONS, PEER).unwrap().unwrap() == before, "the stored session is behind");

    let restarted = PddbStore::new_buffering(records);
    let (_log, _ops, events) = start(executor, restarted, vec![vec![second, third]]).await;
    assert_eq!(next_text(&events).await, "second", "sent again, it can be read");
    assert_eq!(next_text(&events).await, "third");
}

#[test]
fn a_damaged_profile_key_does_not_stop_a_send() { on_big_stack(damaged_profile_key_send); }

async fn damaged_profile_key_send(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(MockBackend::new());
    let store = linked_store_on(backend.clone()).await;
    backend.put(PROFILE_KEYS, PEER, &[]).unwrap();
    let (log, ops, events) = start(executor, store, vec![]).await;
    send_completes(&ops, &events).await;
    assert_eq!(count(&log, &format!("signed-in PUT /v1/messages/{PEER}")), 1, "sent without a seal");
}

#[test]
fn the_next_message_replaces_a_damaged_profile_key() {
    on_big_stack(|e| damaged_record_of_a_contact(e, PROFILE_KEYS));
}

#[test]
fn the_next_message_replaces_a_damaged_contact() {
    on_big_stack(|e| damaged_record_of_a_contact(e, "signal.contacts"));
}

async fn damaged_record_of_a_contact(executor: &'static LocalExecutor<'static>, dict: &str) {
    let backend = Arc::new(MockBackend::new());
    let mut store = linked_store_on(backend.clone()).await;
    store.save_contact(&bill()).await.unwrap();
    let envelope = message_from_peer(&store).await;
    backend.put(dict, PEER, &[]).unwrap();
    let (_log, _ops, events) = start(executor, store, vec![vec![envelope]]).await;
    assert!(matches!(next_event(&events).await, Event::Message { body, .. } if body == "hi"));
    let end = Instant::now() + Duration::from_secs(10);
    while backend.get(dict, PEER).unwrap().unwrap().is_empty() && Instant::now() < end {
        futures_timer::Delay::new(Duration::from_millis(10)).await;
    }
    assert!(!backend.get(dict, PEER).unwrap().unwrap().is_empty(), "{dict} is still damaged");
}

#[test]
fn a_new_group_key_replaces_a_damaged_one() { on_big_stack(damaged_sender_key); }

async fn damaged_sender_key(executor: &'static LocalExecutor<'static>) {
    use presage::libsignal_service::protocol::{
        create_sender_key_distribution_message, group_decrypt, group_encrypt,
    };

    let mut rng = rand::rng();
    let backend = Arc::new(MockBackend::new());
    let store = linked_store_on(backend.clone()).await;
    let peer = ProtocolAddress::new(PEER.into(), DeviceId::new(1).unwrap());
    let group = uuid::Uuid::from_u128(1);
    let mut keys =
        InMemSignalProtocolStore::new(IdentityKeyPair::generate(&mut rng), 1).unwrap().sender_key_store;
    let new_key = create_sender_key_distribution_message(&peer, group, &mut keys, &mut rng).await.unwrap();
    let message = DataMessage { body: Some("hi".into()), timestamp: Some(1), ..Default::default() };
    let contents = [
        Content {
            sender_key_distribution_message: Some(new_key.serialized().to_vec()),
            ..Default::default()
        },
        Content { data_message: Some(message), ..Default::default() },
    ];
    let envelopes = messages_from(&store, PEER, 1, contents).await;
    let record = format!("{PEER}.1.{}", group.simple());
    backend.put("signal.protocol.aci.sender_key", &record, &[1, 2, 3]).unwrap();

    let (_log, _ops, events) = start(executor, store.clone(), vec![envelopes]).await;
    assert!(matches!(next_event(&events).await, Event::Message { body, .. } if body == "hi"));
    let sealed = group_encrypt(&mut keys, &peer, group, b"to the group", &mut rng).await.unwrap();
    let opened = group_decrypt(sealed.serialized(), &mut store.aci_protocol_store(), &peer).await;
    assert_eq!(opened.unwrap(), b"to the group");
}

#[test]
fn a_message_to_a_contact_carries_the_stored_timer_and_its_version() {
    on_big_stack(|e| sent_timer(e, Some((60, 3)), "timer Some(60) version Some(3)"));
}

#[test]
fn a_message_to_someone_without_a_contact_record_carries_no_timer() {
    on_big_stack(|e| sent_timer(e, None, "timer None version Some(0)"));
}

fn contact(uuid: &str, expire_timer: u32, expire_timer_version: u32) -> Contact {
    Contact {
        uuid: uuid.parse().unwrap(),
        phone_number: None,
        name: "Bill".into(),
        verified: Default::default(),
        profile_key: vec![],
        expire_timer,
        expire_timer_version,
        inbox_position: 0,
        avatar: None,
    }
}

async fn sent_timer(executor: &'static LocalExecutor<'static>, stored: Option<(u32, u32)>, expected: &str) {
    let mut store = linked_store().await;
    if let Some((timer, version)) = stored {
        store.save_contact(&contact(NO_PROFILE_KEY, timer, version)).await.unwrap();
    }
    let (log, ops, events) = start(executor, store, vec![]).await;
    let send = InnerSend { recipient: NO_PROFILE_KEY.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    assert!(matches!(next_event(&events).await, Event::SendComplete { timestamp: 1 }));

    println!("{}", log.lock().unwrap().join("\n"));
    assert_eq!(count(&log, &format!("to {NO_PROFILE_KEY} {expected}")), 1);
}

#[test]
fn a_send_without_an_answer_ends_and_the_next_one_goes_out() { on_big_stack(send_without_answer); }

async fn send_without_answer(executor: &'static LocalExecutor<'static>) {
    let (log, ops, events) = start(executor, linked_store().await, vec![]).await;
    let send = |recipient: &str, timestamp| {
        WorkerOp::Send(InnerSend { recipient: recipient.into(), body: "hi".into(), timestamp })
    };
    ops.send(send(SILENT, 1)).await.unwrap();
    ops.send(send(PEER, 2)).await.unwrap();
    assert!(matches!(next_event(&events).await, Event::SendComplete { timestamp: 2 }));
    assert_eq!(count(&log, &format!("PUT /v1/messages/{SILENT}")), 1, "sent once");
}
