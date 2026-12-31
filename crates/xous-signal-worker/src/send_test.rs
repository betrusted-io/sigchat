use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_executor::LocalExecutor;
use base64::prelude::*;
use presage::libsignal_service::cipher::SealedSenderDecryptionError;
use presage::libsignal_service::pre_keys::KyberPreKeyStoreExt;
use presage::libsignal_service::prelude::{ProfileKey, ProtobufMessage};
use presage::libsignal_service::profile_cipher::ProfileCipher;
use presage::libsignal_service::profile_name::ProfileName;
use presage::libsignal_service::proto::{
    Content, DataMessage, Envelope, GroupContextV2, ReceiptMessage, SyncMessage, WebSocketMessage,
    WebSocketRequestMessage, WebSocketResponseMessage, envelope, receipt_message, sync_message,
    web_socket_message::Type,
};
use presage::libsignal_service::protocol::{
    DeviceId, GenericSignedPreKey, IdentityKeyPair, IdentityKeyStore, InMemSignalProtocolStore, KeyPair,
    KyberPreKeyRecord, KyberPreKeyStore, PreKeyBundle, PreKeySignalMessage, ProtocolAddress,
    SenderCertificate, ServerCertificate, ServiceId, SessionStore, SignalProtocolError, SignedPreKeyRecord,
    SignedPreKeyStore, Timestamp, create_sender_key_distribution_message, kem, message_decrypt_prekey,
    message_encrypt, process_prekey_bundle,
};
use presage::libsignal_service::session_store::SessionStoreExt;
use presage::libsignal_service::transport::{
    self, BasicAuth, HeaderMap, HttpClient, HttpError, HttpRequest, HttpResponse, WebSocketChannels, WsFrame,
};
use presage::model::contacts::Contact;
use presage::store::{ContentsStore, StateStore, Store};
use presage_store_pddb::{KvBackend, MockBackend};

use super::*;
use crate::msgreq::{GateOutcome, PendingMsg, RequestStore, gate_decision};

const OWN: &str = "00000000-0000-4000-8000-000000000001";
const OWN_NUMBER: &str = "PNI:00000000-0000-4000-8000-000000000002";
const PEER: &str = "00000000-0000-4000-8000-000000000003";
const HANGS_UP: &str = "00000000-0000-4000-8000-000000000004";
const NO_PROFILE_KEY: &str = "00000000-0000-4000-8000-00000000000a";
const SILENT: &str = "00000000-0000-4000-8000-00000000000d";
const REFUSED: &str = "00000000-0000-4000-8000-000000000005";
const SERVER_FAILS: &str = "00000000-0000-4000-8000-000000000006";
const HANGS_UP_THEN_PANICS: &str = "00000000-0000-4000-8000-00000000000b";
const COPY_FAILS: &str = "00000000-0000-4000-8000-000000000007";
const COPY_IS_CUT: &str = "00000000-0000-4000-8000-000000000008";
const COPY_HANGS: &str = "00000000-0000-4000-8000-000000000012";
const LAST_CONNECTION: &str = "00000000-0000-4000-8000-000000000009";
const TWO_DEVICES: &str = "00000000-0000-4000-8000-00000000000c";
const ONE_IS_GONE: &str = "the second device is gone";
const REFUSES_SEALED: &str = "00000000-0000-4000-8000-000000000011";
const HANGS_UP_THEN_REFUSES: &str = "00000000-0000-4000-8000-00000000000f";
const AFTER_IT: &str = "00000000-0000-4000-8000-000000000013";
const GROUP_CREDENTIALS: &str = "/v1/certificate/auth/group";
const DELIVERY_CERTIFICATE: &str = "/v1/certificate/delivery";
const PREKEY_COUNT: &str = "/v2/keys?identity=ACI";
const PROFILE_KEYS: &str = "signal.profile_keys";
const QUEUE_EMPTY: &[u8] = b"the queue is empty";

type Log = Arc<Mutex<Vec<String>>>;
type Envelopes = Arc<Mutex<VecDeque<Vec<Vec<u8>>>>>;

#[derive(Clone, Copy, Default)]
enum GroupFetch {
    #[default]
    Panics,
    Hangs,
    Fails,
    FailsLate,
}

#[derive(Default)]
struct FakeServer {
    log: Log,
    envelopes: Envelopes,
    group_fetch: GroupFetch,
    closes_at: Option<&'static str>,
}

impl FakeServer {
    fn with(envelopes: Vec<Vec<Vec<u8>>>) -> Self {
        Self { envelopes: Arc::new(Mutex::new(envelopes.into())), ..Default::default() }
    }
}

#[async_trait::async_trait(?Send)]
impl HttpClient for FakeServer {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.log.lock().unwrap().push(format!("http {} {}", request.method, request.url.path()));
        if request.url.path() == GROUP_CREDENTIALS {
            match self.group_fetch {
                GroupFetch::Panics => panic!("a group is fetched"),
                GroupFetch::Hangs => std::future::pending().await,
                GroupFetch::Fails => {}
                GroupFetch::FailsLate => futures_timer::Delay::new(Duration::from_secs(4)).await,
            }
        }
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
        let (log, envelopes, closes_at) = (self.log.clone(), self.envelopes.clone(), self.closes_at);
        let name = if auth.is_some() { "signed-in" } else { "anonymous" };
        log.lock().unwrap().push(format!("{name} open"));
        if count(&log, HANGS_UP_THEN_PANICS) > 0 {
            panic!("a connection is opened again");
        }
        if count(&log, LAST_CONNECTION) > 0 {
            return Err(HttpError::Network("no network any more".into()));
        }
        std::thread::spawn(move || serve(name, log, envelopes, closes_at, from_client, to_client));
        Ok(WebSocketChannels { outgoing, incoming })
    }
}

async fn keys(phone: &mut InMemSignalProtocolStore, devices: &[u32]) -> Vec<u8> {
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
    let device = |id| {
        serde_json::json!({
            "deviceId": id, "registrationId": 1,
            "signedPreKey": {"keyId": 1, "publicKey": b64(&s), "signature": b64(&sign(&s))},
            "pqPreKey": {"keyId": 1, "publicKey": b64(&k), "signature": b64(&sign(&k))},
        })
    };
    serde_json::to_vec(&serde_json::json!({
        "identityKey": b64(&identity.identity_key().serialize()),
        "devices": devices.iter().map(device).collect::<Vec<_>>(),
    }))
    .unwrap()
}

async fn first_message(phone: &mut InMemSignalProtocolStore, to: &str, body: &[u8]) -> Option<DataMessage> {
    let body: serde_json::Value = serde_json::from_slice(body).unwrap();
    let message = &body["messages"][0];
    let keys_are_from_here = phone.get_signed_pre_key(1.into()).await.is_ok();
    if message["type"] != 3 || !keys_are_from_here {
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
    closes_at: Option<&'static str>,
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
            log.lock().unwrap().push(format!("{name} ack {} {}", r.id.unwrap(), r.status.unwrap()));
            continue;
        }
        let req = msg.request.unwrap();
        let (verb, path) = (req.verb.unwrap(), req.path.unwrap());
        let sent = req.body.unwrap_or_default();
        let json: serde_json::Value = serde_json::from_slice(&sent).unwrap_or_default();
        let at = json["timestamp"].as_u64().map(|t| format!(" at {t}")).unwrap_or_default();
        log.lock().unwrap().push(format!("{name} {verb} {path}{at}"));
        if closes_at.is_some_and(|start| path.starts_with(start)) {
            return;
        }
        let hangs_up = [HANGS_UP, HANGS_UP_THEN_REFUSES, HANGS_UP_THEN_PANICS];
        let hangs_up = hangs_up.map(|r| format!("/v1/messages/{r}"));
        if hangs_up.contains(&path) && count(&log, &format!("PUT {path}")) == 1 {
            return;
        }
        if let Some(to) = path.strip_prefix("/v1/messages/").filter(|to| *to != TWO_DEVICES) {
            let to = to.split('?').next().unwrap();
            if let Some(m) = block_on(first_message(&mut phone, to, &sent)) {
                let (timer, version) = (m.expire_timer, m.expire_timer_version);
                log.lock().unwrap().push(format!("to {to} timer {timer:?} version {version:?}"));
            }
        }
        let copy = format!("PUT /v1/messages/{OWN}");
        let cut = count(&log, COPY_IS_CUT) + count(&log, LAST_CONNECTION) > 0;
        if path.ends_with(OWN) && cut && count(&log, &copy) == 1 {
            return;
        }
        let copy_hangs = path.ends_with(OWN) && count(&log, COPY_HANGS) > 0;
        if path == format!("/v1/messages/{SILENT}") || copy_hangs {
            continue;
        }
        let one_is_gone = count(&log, ONE_IS_GONE) > 0;
        let is_for =
            |n| path.ends_with(TWO_DEVICES) && json["messages"].as_array().is_some_and(|m| m.len() == n);
        let misses_a_device = !one_is_gone && is_for(1);
        let names_a_gone_device = one_is_gone && is_for(2);
        let body = match path.as_str() {
            _ if misses_a_device => br#"{"missingDevices":[2],"extraDevices":[]}"#.to_vec(),
            _ if names_a_gone_device => br#"{"missingDevices":[],"extraDevices":[2]}"#.to_vec(),
            p if p == format!("/v2/keys/{TWO_DEVICES}/*") => block_on(keys(&mut phone, &[1, 2])),
            p if p == format!("/v2/keys/{TWO_DEVICES}/2") => block_on(keys(&mut phone, &[2])),
            p if p.starts_with("/v1/messages/") => br#"{"needsSync":false}"#.to_vec(),
            p if p.starts_with("/v2/keys/0") => block_on(keys(&mut phone, &[1])),
            p if p.starts_with("/v2/keys?") => br#"{"count":100,"pqCount":100}"#.to_vec(),
            p if p.starts_with(&peer_profile) => profile(),
            p if p.starts_with(&format!("/v1/profile/{REFUSES_SEALED}/")) => profile(),
            p if p.starts_with(DELIVERY_CERTIFICATE) => {
                let certificate = BASE64_STANDARD.encode(certificate().serialized().unwrap());
                serde_json::to_vec(&serde_json::json!({ "certificate": certificate })).unwrap()
            }
            _ => Vec::new(),
        };
        if path == format!("/v1/messages/{OWN}") || path.starts_with(&peer_profile) {
            request(7, "/api/v1/queue/empty", None);
        }
        if path == PREKEY_COUNT {
            let batch = batch.take().unwrap_or_default();
            let closes = batch.last().is_some_and(|last| last.is_empty());
            for envelope in batch {
                if envelope.is_empty() {
                    std::thread::sleep(Duration::from_millis(300));
                } else if envelope == QUEUE_EMPTY {
                    request(7, "/api/v1/queue/empty", None);
                } else {
                    request(8, "/api/v1/message", Some(envelope));
                }
            }
            if closes {
                return;
            }
        }
        let status = match path.strip_prefix("/v1/messages/") {
            Some(REFUSED | HANGS_UP_THEN_REFUSES) => 403,
            Some(SERVER_FAILS) => 500,
            Some(REFUSES_SEALED) if name == "anonymous" => 401,
            Some(TWO_DEVICES) if misses_a_device || names_a_gone_device => 409,
            Some(OWN) if count(&log, COPY_FAILS) > 0 => 500,
            _ => 200,
        };
        let response = WebSocketResponseMessage {
            id: req.id,
            status: Some(status),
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
    let mut store = PddbStore::new(backend);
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
    store.save_sender_certificate(&certificate()).await.unwrap();
    store
}

fn certificate() -> SenderCertificate {
    let mut rng = rand::rng();
    let (root, server, own) =
        (KeyPair::generate(&mut rng), KeyPair::generate(&mut rng), KeyPair::generate(&mut rng));
    let server_cert = ServerCertificate::new(1, server.public_key, &root.private_key, &mut rng).unwrap();
    SenderCertificate::new(
        OWN.into(),
        None,
        own.public_key,
        DeviceId::new(2).unwrap(),
        Timestamp::from_epoch_millis(4_000_000_000_000),
        server_cert,
        &server.private_key,
        &mut rng,
    )
    .unwrap()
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

async fn messages_from(
    store: &PddbStore,
    sender: &str,
    key_id: u32,
    contents: impl IntoIterator<Item = Content>,
) -> Vec<Vec<u8>> {
    messages_to(store, OWN, sender, key_id, contents).await
}

fn service_id(name: &str) -> Vec<u8> {
    ServiceId::parse_from_service_id_string(name).unwrap().service_id_binary()
}

async fn messages_to(
    store: &PddbStore,
    address: &str,
    sender: &str,
    key_id: u32,
    contents: impl IntoIterator<Item = Content>,
) -> Vec<Vec<u8>> {
    let mut rng = rand::rng();
    let now = std::time::SystemTime::now();
    let mut own_keys =
        if address == OWN_NUMBER { store.pni_protocol_store() } else { store.aci_protocol_store() };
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

    let own = ProtocolAddress::new(address.into(), DeviceId::new(2).unwrap());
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
            source_service_id_binary: Some(service_id(sender)),
            source_device: Some(1),
            destination_service_id_binary: Some(service_id(address)),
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
    start_with(FakeServer::with(envelopes), executor, store).await
}

async fn start_with(
    server: FakeServer,
    executor: &'static LocalExecutor<'static>,
    store: PddbStore,
) -> (Log, Sender<WorkerOp>, Receiver<Event>) {
    let log = server.log.clone();
    let (ops, events) = start_on(executor, store, Arc::new(server), network_is_up).await;
    assert!(matches!(events.recv().await.unwrap(), Event::ReceiveStarted));
    (log, ops, events)
}

async fn manager_on(
    executor: &'static LocalExecutor<'static>,
    store: PddbStore,
    http: Arc<dyn HttpClient + Send + Sync>,
) -> Manager<PddbStore, Registered> {
    transport::set_http_client(http);
    transport::set_task_spawner(Box::new(|task| executor.spawn(task).detach()));
    presage::set_executor(executor);
    Manager::load_registered(store).await.unwrap()
}

async fn start_on(
    executor: &'static LocalExecutor<'static>,
    store: PddbStore,
    http: Arc<dyn HttpClient + Send + Sync>,
    network_up: fn() -> bool,
) -> (Sender<WorkerOp>, Receiver<Event>) {
    let manager = manager_on(executor, store.clone(), http).await;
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
fn a_refused_message_is_not_sent_and_one_without_an_answer_is_unconfirmed() { on_big_stack(two_ends); }

async fn two_ends(executor: &'static LocalExecutor<'static>) {
    let (_log, ops, events) = start(executor, linked_store().await, vec![]).await;
    for (recipient, timestamp) in [(REFUSED, 1), (SERVER_FAILS, 2)] {
        let send = InnerSend { recipient: recipient.into(), body: "hi".into(), timestamp };
        ops.send(WorkerOp::Send(send)).await.unwrap();
    }
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendError { timestamp: Some(1), .. }), "unexpected event: {event:?}");
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendUnconfirmed { timestamp: 2 }), "unexpected event: {event:?}");
}

#[test]
fn a_refusal_after_a_try_without_an_answer_stays_unconfirmed() { on_big_stack(refused_later); }

async fn refused_later(executor: &'static LocalExecutor<'static>) {
    let (log, ops, events) = start(executor, linked_store().await, vec![]).await;
    let send = InnerSend { recipient: HANGS_UP_THEN_REFUSES.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendUnconfirmed { timestamp: 1 }), "unexpected event: {event:?}");
    assert_eq!(count(&log, &format!("PUT /v1/messages/{HANGS_UP_THEN_REFUSES}")), 2, "tried again");
}

#[test]
fn a_panic_during_a_send_leaves_it_unconfirmed() { on_big_stack(panicking_send); }

async fn panicking_send(executor: &'static LocalExecutor<'static>) {
    let (_log, ops, events) = start(executor, linked_store().await, vec![]).await;
    let send = InnerSend { recipient: HANGS_UP_THEN_PANICS.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendUnconfirmed { timestamp: 1 }), "unexpected event: {event:?}");
}

#[test]
fn a_panic_after_the_message_has_left_leaves_it_unconfirmed() { on_big_stack(panicking_copy); }

async fn panicking_copy(executor: &'static LocalExecutor<'static>) {
    let refused = |dict: &str, key: &str| {
        assert!(dict != SESSIONS || key != OWN, "the session for the copy is written");
        false
    };
    let store = linked_store_on(Arc::new(Refuses { records: Default::default(), refused })).await;
    let (log, ops, events) = start(executor, store, vec![]).await;
    let send = InnerSend { recipient: PEER.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendUnconfirmed { timestamp: 1 }), "unexpected event: {event:?}");
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 1);
}

#[test]
fn a_message_that_no_try_got_to_is_not_sent() { on_big_stack(never_left); }

async fn never_left(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(MockBackend::new());
    let store = linked_store_on(backend.clone()).await;
    backend.delete("signal.state", "sender_certificate").unwrap();
    let server = FakeServer { closes_at: Some(DELIVERY_CERTIFICATE), ..Default::default() };
    let (log, ops, events) = start_with(server, executor, store).await;
    let send = InnerSend { recipient: PEER.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendError { timestamp: Some(1), .. }), "unexpected event: {event:?}");
    assert_eq!(count(&log, DELIVERY_CERTIFICATE), 6);
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 0);
}

#[test]
fn a_message_that_no_try_got_an_answer_for_waits_for_a_receipt() { on_big_stack(never_answered); }

async fn never_answered(executor: &'static LocalExecutor<'static>) {
    let server = FakeServer { closes_at: Some("/v1/messages/"), ..Default::default() };
    let log = server.log.clone();
    let mut manager = manager_on(executor, linked_store().await, Arc::new(server)).await;
    let (event_tx, events) = async_channel::bounded(16);
    let mut kept = KeptState::default();
    let send = InnerSend { recipient: PEER.into(), body: "hi".into(), timestamp: 1 };
    let grace = Duration::from_millis(500);
    handle_send(&mut manager, send, &event_tx, &mut kept, grace).await;
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 6);
    let pending = &mut kept.pending_unconfirmed_sends;
    assert!(pending.get(&1).is_some_and(|(to, _)| to.service_id_string() == PEER));
    sweep_expired_pending_sends(pending, Duration::ZERO, &event_tx).await;
    assert!(events.is_empty(), "nothing is said while a receipt can still come");

    futures_timer::Delay::new(grace).await;
    sweep_expired_pending_sends(pending, Duration::ZERO, &event_tx).await;
    assert!(matches!(events.try_recv(), Ok(Event::SendUnconfirmed { timestamp: 1 })));
}

#[test]
fn a_message_is_sent_when_only_the_copy_to_the_own_devices_fails() { on_big_stack(failed_copy); }

async fn failed_copy(executor: &'static LocalExecutor<'static>) {
    let (log, ops, events) = start(executor, linked_store().await, vec![]).await;
    let send = InnerSend { recipient: COPY_FAILS.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendComplete { timestamp: 1 }), "unexpected event: {event:?}");
    assert_eq!(count(&log, &format!("PUT /v1/messages/{OWN}")), 1, "the copy was tried");
}

#[test]
fn a_copy_cut_off_by_a_closed_connection_is_sent_again_without_the_message() { on_big_stack(cut_copy); }

async fn cut_copy(executor: &'static LocalExecutor<'static>) {
    let (log, ops, events) = start(executor, linked_store().await, vec![]).await;
    let send = InnerSend { recipient: COPY_IS_CUT.into(), body: "hi".into(), timestamp: 11 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendComplete { timestamp: 11 }), "unexpected event: {event:?}");
    assert_eq!(count(&log, &format!("PUT /v1/messages/{COPY_IS_CUT} at 11")), 1, "the message");
    assert_eq!(count(&log, &format!("PUT /v1/messages/{OWN} at 11")), 2, "the copy");
}

fn delivery_receipt(timestamp: u64) -> Content {
    let delivery = receipt_message::Type::Delivery.into();
    let receipt = ReceiptMessage { r#type: Some(delivery), timestamp: vec![timestamp] };
    Content { receipt_message: Some(receipt), ..Default::default() }
}

#[test]
fn a_receipt_that_came_during_the_next_send_still_counts() { on_big_stack(receipt_behind_a_send); }

async fn receipt_behind_a_send(executor: &'static LocalExecutor<'static>) {
    let store = linked_store().await;
    let mut envelopes = vec![Vec::new(); 40];
    envelopes.push(message_from(&store, SILENT, 1, delivery_receipt(1)).await);
    let (_log, ops, events) = start(executor, store, vec![envelopes]).await;
    for timestamp in [1, 2] {
        let send = InnerSend { recipient: SILENT.into(), body: "hi".into(), timestamp };
        ops.send(WorkerOp::Send(send)).await.unwrap();
    }
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendComplete { timestamp: 1 }), "unexpected event: {event:?}");
    assert!(matches!(next_event(&events).await, Event::DeliveryReceipt { .. }));
    assert!(matches!(next_event(&events).await, Event::SendUnconfirmed { timestamp: 2 }));
}

#[test]
fn a_receipt_behind_a_message_in_hand_still_counts() { on_big_stack(receipt_behind_a_group); }

async fn receipt_behind_a_group(executor: &'static LocalExecutor<'static>) {
    let store = linked_store().await;
    let mut envelopes = vec![Vec::new(); 40];
    envelopes.push(group_message(&store, 2, vec![7; 32]).await);
    envelopes.push(message_from(&store, SILENT, 1, delivery_receipt(1)).await);
    let server = FakeServer { group_fetch: GroupFetch::FailsLate, ..FakeServer::with(vec![envelopes]) };
    let (_log, ops, events) = start_with(server, executor, store).await;
    for timestamp in [1, 2] {
        let send = InnerSend { recipient: SILENT.into(), body: "hi".into(), timestamp };
        ops.send(WorkerOp::Send(send)).await.unwrap();
    }
    assert_eq!(next_text(&events).await, "group");
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendComplete { timestamp: 1 }), "unexpected event: {event:?}");
    assert!(matches!(next_event(&events).await, Event::DeliveryReceipt { .. }));
    assert!(matches!(next_event(&events).await, Event::SendUnconfirmed { timestamp: 2 }));
}

#[test]
fn a_receipt_that_the_server_kept_for_the_next_connection_counts() { on_big_stack(receipt_after_a_cut); }

async fn receipt_after_a_cut(executor: &'static LocalExecutor<'static>) {
    let store = linked_store().await;
    let ends_during_the_second_send = vec![Vec::new(); 45];
    let mut next = vec![Vec::new(); 5];
    next.push(message_from(&store, SILENT, 1, delivery_receipt(1)).await);
    next.push(QUEUE_EMPTY.to_vec());
    let (_log, ops, events) = start(executor, store, vec![ends_during_the_second_send, next]).await;
    for timestamp in [1, 2] {
        let send = InnerSend { recipient: SILENT.into(), body: "hi".into(), timestamp };
        ops.send(WorkerOp::Send(send)).await.unwrap();
    }
    assert!(matches!(next_event(&events).await, Event::ReceiveError(t) if t == CONNECTION_ENDED));
    assert!(matches!(next_event(&events).await, Event::ReceiveStarted));
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendComplete { timestamp: 1 }), "unexpected event: {event:?}");
    assert!(matches!(next_event(&events).await, Event::DeliveryReceipt { .. }));
    assert!(matches!(next_event(&events).await, Event::SendUnconfirmed { timestamp: 2 }));
}

#[test]
fn a_queue_that_is_never_empty_delays_the_end_of_a_send_only_for_a_time() { on_big_stack(queue_never_empty); }

async fn queue_never_empty(executor: &'static LocalExecutor<'static>) {
    let closes_at = Some("/v1/messages/");
    let server = FakeServer { closes_at, ..FakeServer::with(vec![vec![QUEUE_EMPTY.to_vec()]]) };
    let (log, ops, events) = start_with(server, executor, linked_store().await).await;
    wait_for(&log, "ack 7", 1).await;
    let send = InnerSend { recipient: SILENT.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    assert!(matches!(next_event(&events).await, Event::ReceiveError(t) if t == CONNECTION_ENDED));
    let ended = Instant::now();
    assert!(matches!(next_event(&events).await, Event::ReceiveStarted));
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendUnconfirmed { timestamp: 1 }), "unexpected event: {event:?}");
    assert!(ended.elapsed() >= QUEUE_LIMIT, "the new connection had that time to bring a receipt");
}

#[test]
fn a_send_ends_although_each_connection_brings_a_message_and_closes() { on_big_stack(short_connections); }

async fn short_connections(executor: &'static LocalExecutor<'static>) {
    let store = linked_store().await;
    let receipts = (0..16).map(|_| delivery_receipt(9));
    let batch = |message| [vec![message], vec![Vec::new(); 5]].concat();
    let batches = messages_from(&store, SILENT, 1, receipts).await.into_iter().map(batch).collect();
    let server = FakeServer::with(batches);
    let left = server.envelopes.clone();
    let (_log, ops, events) = start_with(server, executor, store).await;
    let began = Instant::now();
    let send = InnerSend { recipient: SILENT.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    while !matches!(next_event(&events).await, Event::SendUnconfirmed { timestamp: 1 }) {}
    assert!(began.elapsed() >= SEND_LIMIT + REPORT_LIMIT, "a receipt had that time to come");
    assert!(!left.lock().unwrap().is_empty(), "no connection had lasted");
}

#[test]
fn a_send_ends_when_no_connection_can_be_opened_any_more() { on_big_stack(no_connection_any_more); }

async fn no_connection_any_more(executor: &'static LocalExecutor<'static>) {
    static REACHABLE: AtomicBool = AtomicBool::new(true);
    let server = FakeServer { closes_at: Some("/v1/messages/"), ..Default::default() };
    let log = server.log.clone();
    let http = Arc::new(Unreachable { server, reachable: || REACHABLE.load(Ordering::Relaxed) });
    let (ops, events) = start_on(executor, linked_store().await, http, network_is_up).await;
    assert!(matches!(next_event(&events).await, Event::ReceiveStarted));
    let send = InnerSend { recipient: SILENT.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    wait_for(&log, &format!("PUT /v1/messages/{SILENT}"), 6).await;
    REACHABLE.store(false, Ordering::Relaxed);
    assert!(matches!(next_event(&events).await, Event::ReceiveError(t) if t == CONNECTION_ENDED));
    wait_for(&log, "no connection", 10).await;
    assert!(events.is_empty(), "the worker still tries often");
    wait_for(&log, "no connection", 19).await;
    assert!(matches!(next_event(&events).await, Event::ReceiveError(t) if t.starts_with("no connection")));
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendUnconfirmed { timestamp: 1 }), "unexpected event: {event:?}");
    assert_eq!(count(&log, "no connection"), 19, "the lost connection was the first failure");
}

#[test]
fn a_receipt_confirms_a_message_whose_copy_gets_no_answer() { on_big_stack(receipt_without_a_copy); }

async fn receipt_without_a_copy(executor: &'static LocalExecutor<'static>) {
    let store = linked_store().await;
    let envelopes = vec![Vec::new(), message_from(&store, COPY_HANGS, 1, delivery_receipt(1)).await];
    let (_log, ops, events) = start(executor, store, vec![envelopes]).await;
    let send = InnerSend { recipient: COPY_HANGS.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendComplete { timestamp: 1 }), "unexpected event: {event:?}");
}

#[test]
fn a_message_whose_copy_gets_no_answer_is_unconfirmed() { on_big_stack(hanging_copy); }

async fn hanging_copy(executor: &'static LocalExecutor<'static>) {
    let (log, ops, events) = start(executor, linked_store().await, vec![]).await;
    let send = InnerSend { recipient: COPY_HANGS.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendUnconfirmed { timestamp: 1 }), "unexpected event: {event:?}");
    assert_eq!(count(&log, &format!("PUT /v1/messages/{OWN}")), 1, "the copy was tried");
}

#[test]
fn a_sent_message_does_not_wait_for_a_second_new_connection() { on_big_stack(last_connection); }

async fn last_connection(executor: &'static LocalExecutor<'static>) {
    let (log, ops, events) = start(executor, linked_store().await, vec![]).await;
    let send = InnerSend { recipient: LAST_CONNECTION.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendComplete { timestamp: 1 }), "unexpected event: {event:?}");
    assert_eq!(count(&log, "signed-in open"), 2, "the first one and one try for the copy");
}

#[test]
fn a_message_that_cannot_be_saved_has_still_been_sent() { on_big_stack(failed_save); }

async fn failed_save(executor: &'static LocalExecutor<'static>) {
    let backend =
        RefusesOnce { record: "signal.contacts", always: true, read: true.into(), ..Default::default() };
    let (log, ops, events) = start(executor, linked_store_on(Arc::new(backend)).await, vec![]).await;
    send_completes(&ops, &events).await;
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 1);
}

#[test]
fn only_an_answer_of_the_server_says_that_a_message_did_not_arrive() {
    type Error = presage::Error<presage_store_pddb::Error>;
    let sending = |e| may_have_arrived(&Error::from(MessageSenderError::ServiceError(e)));
    assert!(!sending(ServiceError::Unauthorized));
    assert!(!sending(ServiceError::RateLimitExceeded { retry_after: None }));
    assert!(!sending(ServiceError::UnhandledResponseCode { http_code: 422 }));
    assert!(sending(ServiceError::UnhandledResponseCode { http_code: 503 }));
    assert!(sending(ServiceError::Timeout { reason: "test" }));
    assert!(sending(ServiceError::WsClosing { reason: "test" }));
    assert!(sending(ServiceError::UnsupportedContent), "an answer that cannot be read");
    assert!(!may_have_arrived(&Error::ServiceError(ServiceError::Timeout { reason: "before the message" })));
    assert!(!may_have_arrived(&Error::from(MessageSenderError::MaximumRetriesLimitExceeded)));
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
    let (log, ops, events) = start(executor, store, envelopes).await;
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
    wait_for(&log, "ack 8 200", 3).await;
    assert_eq!(count(&log, "ack 8 200"), 3, "each message is answered once");
}

#[test]
fn a_panic_answers_the_message_in_hand_and_not_the_next() { on_big_stack(panic_in_a_burst); }

async fn panic_in_a_burst(executor: &'static LocalExecutor<'static>) {
    let slow_save = |dict: &str, _: &str| {
        if dict == SESSIONS {
            thread::sleep(Duration::from_millis(600));
        }
        false
    };
    let store = linked_store_on(Arc::new(Refuses { records: Default::default(), refused: slow_save })).await;
    let bad = group_message(&store, 2, vec![7; 32]).await;
    let envelopes = vec![vec![bad, Vec::new(), message_from_peer(&store).await]];
    let (log, _ops, events) = start(executor, store, envelopes).await;
    let text = "Signal stopped, starting it again in 2 s";
    assert!(matches!(next_event(&events).await, Event::ReceiveError(t) if t == text));
    assert!(matches!(next_event(&events).await, Event::ReceiveStarted));
    assert_eq!(count(&log, "ack 8 200"), 1, "the server has the answer for the first");
    assert_eq!(count(&log, "ack 8"), 1, "and none for the second");
}

#[test]
fn a_delivery_receipt_from_the_server_is_handed_on_and_answered() { on_big_stack(receipt_from_the_server); }

async fn receipt_from_the_server(executor: &'static LocalExecutor<'static>) {
    let id = |name| Some(uuid::Uuid::parse_str(name).unwrap().into_bytes().to_vec());
    let receipt = Envelope {
        r#type: Some(envelope::Type::ServerDeliveryReceipt.into()),
        source_service_id_binary: id(PEER),
        source_device: Some(1),
        destination_service_id_binary: id(OWN),
        timestamp: Some(5),
        server_timestamp: Some(6),
        ..Default::default()
    };
    let envelopes = vec![vec![receipt.encode_to_vec()]];
    let (log, _ops, events) = start(executor, linked_store().await, envelopes).await;
    match next_event(&events).await {
        Event::DeliveryReceipt { timestamps, sender } => {
            assert_eq!((timestamps, sender.as_str()), (vec![5], PEER));
        }
        other => panic!("unexpected event: {other:?}"),
    }
    wait_for(&log, "ack 8 ", 1).await;
    assert_eq!(count(&log, "ack 8 200"), 1);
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
    let http = Arc::new(FakeServer::with(envelopes));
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

fn text(body: &str) -> DataMessage {
    DataMessage { body: Some(body.into()), timestamp: Some(1), ..Default::default() }
}

#[test]
fn a_first_message_to_the_phone_number_arrives() { on_big_stack(message_to_the_number); }

async fn message_to_the_number(executor: &'static LocalExecutor<'static>) {
    let store = linked_store().await;
    let texts = ["to your number", "a second one"];
    let contents = texts.map(|t| Content { data_message: Some(text(t)), ..Default::default() });
    let envelopes = messages_to(&store, OWN_NUMBER, PEER, 2, contents).await;
    let (log, ops, events) = start(executor, store, vec![envelopes]).await;
    for expected in texts {
        match next_event(&events).await {
            Event::Message { sender, body, outgoing, .. } => {
                assert_eq!((sender.as_str(), body.as_str(), outgoing), (PEER, expected, false));
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
    send_completes(&ops, &events).await;
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 1, "the answer goes to the account");
}

#[test]
fn a_message_without_a_sender_to_the_phone_number_is_passed_over() { on_big_stack(message_without_a_sender); }

async fn message_without_a_sender(executor: &'static LocalExecutor<'static>) {
    let store = linked_store().await;
    let content = Content { data_message: Some(text("from nobody")), ..Default::default() };
    let envelope = messages_to(&store, OWN_NUMBER, PEER, 2, [content]).await.remove(0);
    let mut envelope = Envelope::decode(&envelope[..]).unwrap();
    envelope.source_service_id_binary = None;
    let envelopes = vec![envelope.encode_to_vec(), message_from_peer(&store).await];
    let (_log, _ops, events) = start(executor, store, vec![envelopes]).await;
    assert!(matches!(next_event(&events).await, Event::Message { body, .. } if body == "hi"));
}

#[test]
fn only_a_copy_from_an_own_device_is_shown() {
    on_big_stack(|e| copies_from_two_senders(e, OWN));
    on_big_stack(|e| copies_from_two_senders(e, OWN_NUMBER));
}

async fn copies_from_two_senders(executor: &'static LocalExecutor<'static>, address: &str) {
    let store = linked_store().await;
    let copy = |body: &str| {
        let sent = sync_message::Sent {
            destination_service_id_binary: Some(service_id(PEER)),
            timestamp: Some(1),
            message: Some(text(body)),
            ..Default::default()
        };
        let sync = SyncMessage { sent: Some(sent), ..Default::default() };
        Content { sync_message: Some(sync), ..Default::default() }
    };
    let mut envelopes = messages_to(&store, address, PEER, 2, [copy("from another account")]).await;
    envelopes.push(message_from(&store, OWN, 3, copy("from my phone")).await);
    let (_log, _ops, events) = start(executor, store, vec![envelopes]).await;
    let first = next_event(&events).await;
    assert!(matches!(first, Event::Message { body, outgoing: true, .. } if body == "from my phone"));
}

#[test]
fn the_numbers_of_the_account_and_of_a_sender_are_plain() { on_big_stack(plain_numbers); }

async fn plain_numbers(_: &'static LocalExecutor<'static>) {
    let mut store = linked_store().await;
    store.save_contact(&bill()).await.unwrap();
    let messages = vec![vec![message_from_peer(&store).await]];
    let envelopes = Arc::new(Mutex::new(messages.into()));
    let http = Arc::new(FakeServer { envelopes, ..Default::default() });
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
    let server = FakeServer { log: log.clone(), ..Default::default() };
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
    assert!(came_up.elapsed() < Duration::from_secs(2), "the pause of 2.3 s was waited out");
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

    let restarted = PddbStore::new(backend.clone());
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
const IDENTITIES: &str = "signal.protocol.aci.identity";
const OWN_DEVICE: &str = "00000000-0000-4000-8000-000000000001.1";
const PEER_DEVICE: &str = "00000000-0000-4000-8000-000000000003.1";

async fn stored_session(backend: &Arc<impl KvBackend + 'static>) -> bool {
    let peer = ProtocolAddress::new(PEER.into(), DeviceId::new(1).unwrap());
    PddbStore::new(backend.clone()).aci_protocol_store().load_session(&peer).await.unwrap().is_some()
}

async fn send_completes(ops: &Sender<WorkerOp>, events: &Receiver<Event>) {
    send_to_completes(PEER, ops, events).await;
}

async fn send_to_completes(recipient: &str, ops: &Sender<WorkerOp>, events: &Receiver<Event>) {
    let send = InnerSend { recipient: recipient.into(), body: "hi".into(), timestamp: 2 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    loop {
        match next_event(events).await {
            Event::ContactResolved { .. } => {}
            Event::SendComplete { timestamp } => break assert_eq!(timestamp, 2),
            other => panic!("unexpected event: {other:?}"),
        }
    }
}

#[test]
fn a_message_whose_session_cannot_be_saved_is_not_sent() { on_big_stack(session_not_saved); }

async fn session_not_saved(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(RefusesOnce { record: SESSIONS, write: true.into(), ..Default::default() });
    let (log, ops, events) = start(executor, linked_store_on(backend.clone()).await, vec![]).await;
    let send = InnerSend { recipient: PEER.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendError { timestamp: Some(1), .. }), "unexpected event: {event:?}");
    assert_eq!(count(&log, "PUT /v1/messages/"), 0, "neither the contact nor the phone has anything");

    send_completes(&ops, &events).await;
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 1);
    assert!(stored_session(&backend).await);
}

#[test]
fn a_failed_save_of_a_send_is_tried_again() { on_big_stack(save_tried_again); }

async fn save_tried_again(executor: &'static LocalExecutor<'static>) {
    static TRIES: AtomicUsize = AtomicUsize::new(0);
    let refused =
        |dict: &str, key: &str| dict == SESSIONS && key == OWN && TRIES.fetch_add(1, Ordering::Relaxed) < 2;
    let backend = Arc::new(Refuses { records: Default::default(), refused });
    let store = linked_store_on(backend.clone()).await;
    let (log, ops, events) = start(executor, store.clone(), vec![]).await;
    send_completes(&ops, &events).await;
    assert_eq!(count(&log, &format!("PUT /v1/messages/{OWN}")), 0, "the copy has failed");
    futures_timer::Delay::new(Duration::from_millis(2500)).await;
    assert_eq!(TRIES.load(Ordering::Relaxed), 2, "a failed save is not repeated for a minute");
    send_completes(&ops, &events).await;
    assert_eq!(TRIES.load(Ordering::Relaxed), 3, "before the copy, after the send, and with the next send");
    let restarted = PddbStore::new(backend.clone());
    for name in [OWN, PEER] {
        let address = ProtocolAddress::new(name.into(), DeviceId::new(1).unwrap());
        let sent = store.aci_protocol_store().load_session(&address).await.unwrap().unwrap();
        let stored = restarted.aci_protocol_store().load_session(&address).await.unwrap();
        let stored = stored.expect("the session is in storage");
        assert_eq!(stored.serialize().unwrap(), sent.serialize().unwrap(), "{name}");
    }
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 2, "no message is sent again");
}

const WRITTEN: &str = "session written";
const TO_CONTACT: &str = "to the contact";
const TO_PHONE: &str = "to the phone";

#[test]
fn a_session_is_written_once_before_each_message_leaves() {
    on_big_stack(|e| {
        let each = &[WRITTEN, TO_CONTACT, WRITTEN, TO_PHONE];
        saved_before_sent(e, PEER, [each, each])
    });
}

#[test]
fn a_session_is_written_for_each_device_before_the_message_leaves() {
    on_big_stack(|e| {
        let first = &[WRITTEN, TO_CONTACT, WRITTEN, WRITTEN, TO_CONTACT, WRITTEN, TO_PHONE];
        let next = &[WRITTEN, WRITTEN, TO_CONTACT, WRITTEN, TO_PHONE];
        saved_before_sent(e, TWO_DEVICES, [first, next])
    });
}

#[test]
fn a_session_is_written_again_when_the_sealed_message_is_refused() {
    on_big_stack(|e| {
        let each = &[WRITTEN, TO_CONTACT, WRITTEN, TO_CONTACT, WRITTEN, TO_PHONE];
        saved_before_sent(e, REFUSES_SEALED, [each, each])
    });
}

async fn saved_before_sent(
    executor: &'static LocalExecutor<'static>,
    recipient: &str,
    expected: [&[&str]; 2],
) {
    let backend = Arc::new(LogsSessions::default());
    let mut store = linked_store_on(backend.clone()).await;
    store.upsert_profile_key(&REFUSES_SEALED.parse().unwrap(), ProfileKey::create([1; 32])).await.unwrap();
    let server = FakeServer { log: backend.log.clone(), ..Default::default() };
    let (log, ops, events) = start_with(server, executor, store).await;
    for expected in expected {
        send_to_completes(recipient, &ops, &events).await;
        let log = std::mem::take(&mut *log.lock().unwrap());
        let of_send = log.iter().filter_map(|line| match line.as_str() {
            WRITTEN => Some(WRITTEN),
            line if line.contains(&format!("PUT /v1/messages/{recipient}")) => Some(TO_CONTACT),
            line if line.contains(&format!("PUT /v1/messages/{OWN}")) => Some(TO_PHONE),
            _ => None,
        });
        assert_eq!(of_send.collect::<Vec<_>>(), expected);
    }
}

#[test]
fn a_message_refused_for_a_device_that_is_gone_goes_to_the_other() { on_big_stack(gone_device); }

async fn gone_device(executor: &'static LocalExecutor<'static>) {
    let (log, ops, events) = start(executor, linked_store().await, vec![]).await;
    let put = format!("PUT /v1/messages/{TWO_DEVICES}");
    send_to_completes(TWO_DEVICES, &ops, &events).await;
    log.lock().unwrap().push(ONE_IS_GONE.into());
    for tries in [2, 1] {
        let before = count(&log, &put);
        send_to_completes(TWO_DEVICES, &ops, &events).await;
        assert_eq!(count(&log, &put) - before, tries);
    }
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

    let restarted = PddbStore::new(backend.clone());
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
fn a_deleted_request_leaves_only_the_keys_of_the_encryption() {
    on_big_stack(|e| deleted_request(e, OWN, "signal.protocol.aci"));
}

#[test]
fn a_deleted_request_to_the_phone_number_leaves_only_the_keys_of_the_encryption() {
    on_big_stack(|e| deleted_request(e, OWN_NUMBER, "signal.protocol.pni"));
}

async fn deleted_request(executor: &'static LocalExecutor<'static>, address: &str, protocol: &str) {
    let (sessions, identities) = (format!("{protocol}.session"), format!("{protocol}.identity"));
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
    let envelopes = messages_to(&store, address, PEER, 1, contents).await;
    let peer = PEER.parse().unwrap();
    let count = |dict: &str| backend.list_keys(dict).unwrap().len();
    let of_sender = || ["contacts", "profile_keys", "profiles"].map(|d| count(&format!("signal.{d}")));

    for (envelope, expected) in envelopes.into_iter().zip(["hi", "hi again"]) {
        let restarted = PddbStore::new(backend.clone());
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
        while count(&sessions) == 0 && Instant::now() < end {
            futures_timer::Delay::new(Duration::from_millis(10)).await;
        }
        assert_eq!(of_sender(), [1, 1, 1], "what the message brought in");

        requests.reject(peer);
        assert_eq!(of_sender(), [0, 0, 0]);
        assert_eq!(backend.list_keys(&sessions).unwrap(), [PEER]);
        assert_eq!(backend.list_keys(&identities).unwrap(), [format!("{PEER}.1")]);
        assert_eq!(format!("{backend:?}").matches(PEER).count(), 2, "no other record names the sender");
    }
}

#[derive(Debug, Default)]
struct LogsSessions {
    records: MockBackend,
    log: Log,
}

impl KvBackend for LogsSessions {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, presage_store_pddb::Error> {
        self.records.get(dict, key)
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), presage_store_pddb::Error> {
        if dict == SESSIONS {
            self.log.lock().unwrap().push("session written".into());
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

async fn saves_and_answers(executor: &'static LocalExecutor<'static>, number: usize) -> Vec<(String, usize)> {
    let backend = Arc::new(LogsSessions::default());
    let store = linked_store_on(backend.clone()).await;
    let unreadable = message_from(&store, OTHER, 2, text_message("unreadable")).await;
    backend.delete("signal.protocol.aci.kyber_prekey", "2").unwrap();
    let mut envelopes = messages_from(&store, PEER, 1, (0..number).map(|_| text_message("hi"))).await;
    envelopes.insert(0, unreadable);
    let server = FakeServer { log: backend.log.clone(), ..FakeServer::with(vec![envelopes]) };
    let (log, _ops, events) = start_with(server, executor, store).await;
    for _ in 0..number {
        assert_eq!(next_text(&events).await, "hi");
    }
    wait_for(&log, "ack 8 200", number + 1).await;

    let mut runs: Vec<(String, usize)> = Vec::new();
    for line in log.lock().unwrap().iter().filter(|l| l.contains("ack 8") || *l == "session written") {
        match runs.last_mut() {
            Some((last, times)) if last == line => *times += 1,
            _ => runs.push((line.clone(), 1)),
        }
    }
    runs
}

#[test]
fn the_server_is_answered_once_the_session_is_written() { on_big_stack(answered_after_save); }

async fn answered_after_save(executor: &'static LocalExecutor<'static>) {
    let written = |times| ("session written".to_string(), times);
    let answered = |times| ("signed-in ack 8 200".to_string(), times);
    assert_eq!(saves_and_answers(executor, 2).await, [written(1), answered(3)]);
    let runs = saves_and_answers(executor, 40).await;
    assert!(runs.starts_with(&[written(1), answered(UNANSWERED_MAX)]), "without a pause: {runs:?}");
}

struct Refuses {
    records: Arc<MockBackend>,
    refused: fn(&str, &str) -> bool,
}

impl std::fmt::Debug for Refuses {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Refuses") }
}

impl KvBackend for Refuses {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, presage_store_pddb::Error> {
        self.records.get(dict, key)
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), presage_store_pddb::Error> {
        if (self.refused)(dict, key) {
            return Err(presage_store_pddb::Error::Backend("refused".into()));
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
fn a_session_that_cannot_be_saved_does_not_stop_receiving() { on_big_stack(refused_session); }

async fn refused_session(executor: &'static LocalExecutor<'static>) {
    let refused = |dict: &str, key: &str| dict == SESSIONS && key == PEER;
    let store = linked_store_on(Arc::new(Refuses { records: Default::default(), refused })).await;
    let mut envelopes = vec![message_from(&store, PEER, 1, text_message("hi")).await];
    let others = messages_from(&store, OTHER, 2, (0..UNANSWERED_MAX).map(|_| text_message("other"))).await;
    envelopes.extend(others);
    let number = envelopes.len();
    let (log, _ops, events) = start(executor, store, vec![envelopes]).await;
    assert_eq!(next_text(&events).await, "hi");
    for _ in 1..number {
        assert_eq!(next_text(&events).await, "other");
    }
    wait_for(&log, "ack 8 500", number).await;
    let answers = ["ack 8 500", "ack 8 200"].map(|answer| count(&log, answer));
    assert_eq!(answers, [number, 0], "each is answered, and the server keeps them all");
}

#[test]
fn a_failed_save_is_not_repeated_when_the_queue_is_empty() { on_big_stack(one_save_in_a_minute); }

async fn one_save_in_a_minute(executor: &'static LocalExecutor<'static>) {
    static TRIES: AtomicUsize = AtomicUsize::new(0);
    let refused = |dict: &str, _: &str| {
        if dict == SESSIONS {
            TRIES.fetch_add(1, Ordering::Relaxed);
        }
        dict == SESSIONS
    };
    let store = linked_store_on(Arc::new(Refuses { records: Default::default(), refused })).await;
    let envelope = message_from_peer(&store).await;
    let (log, _ops, events) = start(executor, store, vec![vec![envelope]]).await;
    assert_eq!(next_text(&events).await, "hi");
    wait_for(&log, "ack 7", 2).await;
    futures_timer::Delay::new(Duration::from_millis(1500)).await;
    assert_eq!(count(&log, "ack 7"), 2, "the server said twice that the queue is empty");
    assert_eq!(TRIES.load(Ordering::Relaxed), 1);
}

#[test]
fn a_message_that_the_storage_failed_on_can_be_read_later() { on_big_stack(refused_identity); }

async fn refused_identity(executor: &'static LocalExecutor<'static>) {
    let refused = |dict: &str, key: &str| dict == "signal.protocol.aci.identity" && key.starts_with(PEER);
    let records = Arc::new(MockBackend::new());
    let store = linked_store_on(Arc::new(Refuses { records: records.clone(), refused })).await;
    let hi = message_from(&store, PEER, 1, text_message("hi")).await;
    let other = message_from(&store, OTHER, 2, text_message("other")).await;
    let (log, _ops, events) = start(executor, store, vec![vec![hi.clone(), other]]).await;
    assert_eq!(next_text(&events).await, "other");
    wait_for(&log, "ack 8 200", 1).await;
    assert_eq!(["ack 8 500", "ack 8 200"].map(|answer| count(&log, answer)), [1, 1]);

    let (_log, _ops, events) = start(executor, PddbStore::new(records), vec![vec![hi]]).await;
    assert_eq!(next_text(&events).await, "hi", "the server kept it and sends it again");
}

const GROUP_KEYS: &str = "signal.protocol.aci.sender_key";

#[derive(Debug, Default)]
struct RefusesOnce {
    records: Arc<MockBackend>,
    record: &'static str,
    always: bool,
    read: AtomicBool,
    write: AtomicBool,
}

impl RefusesOnce {
    fn check(&self, dict: &str, key: &str, refuse: &AtomicBool) -> Result<(), presage_store_pddb::Error> {
        if [dict, key].contains(&self.record) && refuse.fetch_and(self.always, Ordering::Relaxed) {
            return Err(presage_store_pddb::Error::Backend("refused".into()));
        }
        Ok(())
    }
}

impl KvBackend for RefusesOnce {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, presage_store_pddb::Error> {
        self.check(dict, key, &self.read)?;
        self.records.get(dict, key)
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), presage_store_pddb::Error> {
        self.check(dict, key, &self.write)?;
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

async fn messages_with_group_key(store: &PddbStore) -> [Vec<u8>; 2] {
    let mut rng = rand::rng();
    let from = ProtocolAddress::new(PEER.into(), DeviceId::new(1).unwrap());
    let mut sender = InMemSignalProtocolStore::new(IdentityKeyPair::generate(&mut rng), 1).unwrap();
    let group = presage::libsignal_service::prelude::Uuid::from_u128(7);
    let key = create_sender_key_distribution_message(&from, group, &mut sender, &mut rng).await.unwrap();
    let content = Content {
        sender_key_distribution_message: Some(key.serialized().to_vec()),
        ..text_message("with a group key")
    };
    messages_from(store, PEER, 1, [content, text_message("second")]).await.try_into().unwrap()
}

async fn group_key_arrives(
    executor: &'static LocalExecutor<'static>,
    store: PddbStore,
    records: &MockBackend,
    envelopes: Vec<Vec<u8>>,
) {
    let (log, _ops, events) = start(executor, store, vec![envelopes.clone()]).await;
    assert_eq!(next_text(&events).await, "with a group key", "the server sent it again");
    wait_for(&log, "ack 8 200", envelopes.len()).await;
    assert_eq!(count(&log, "ack 8 200"), envelopes.len());
    assert_eq!(records.list_keys(GROUP_KEYS).unwrap().len(), 1, "the group key is in storage");
}

#[test]
fn a_message_whose_group_key_cannot_be_read_comes_again() {
    on_big_stack(|e| unread_group_key(e, false));
    on_big_stack(|e| unread_group_key(e, true));
}

async fn unread_group_key(executor: &'static LocalExecutor<'static>, restart: bool) {
    let backend = Arc::new(RefusesOnce { record: GROUP_KEYS, read: true.into(), ..Default::default() });
    let store = linked_store_on(backend.clone()).await;
    let [message, second] = messages_with_group_key(&store).await;
    let other = message_from(&store, OTHER, 2, text_message("other")).await;
    let envelopes = vec![message.clone(), second, other];
    let (log, _ops, events) = start(executor, store.clone(), vec![envelopes]).await;
    assert_eq!(next_text(&events).await, "second");
    assert_eq!(next_text(&events).await, "other");
    wait_for(&log, "ack 8 200", 2).await;
    assert_eq!(["ack 8 500", "ack 8 200"].map(|answer| count(&log, answer)), [1, 2]);

    let store = if restart { PddbStore::new(backend.clone()) } else { store };
    group_key_arrives(executor, store, &backend.records, vec![message]).await;
}

#[test]
fn an_unreadable_message_behind_one_that_stays_on_the_server_stays_too() { on_big_stack(unread_behind); }

async fn unread_behind(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(RefusesOnce { record: GROUP_KEYS, read: true.into(), ..Default::default() });
    let store = linked_store_on(backend.clone()).await;
    let [message, _] = messages_with_group_key(&store).await;
    let unreadable = message_from(&store, OTHER, 2, text_message("unreadable")).await;
    backend.delete("signal.protocol.aci.kyber_prekey", "2").unwrap();
    let envelopes = vec![message, unreadable];
    let (log, _ops, _events) = start(executor, store.clone(), vec![envelopes.clone()]).await;
    wait_for(&log, "ack 8", 2).await;
    futures_timer::Delay::new(Duration::from_millis(1500)).await;
    assert_eq!(["ack 8 500", "ack 8 200"].map(|answer| count(&log, answer)), [2, 0]);

    group_key_arrives(executor, store, &backend.records, envelopes).await;
}

#[test]
fn a_message_that_stays_on_the_server_comes_with_a_new_connection() { on_big_stack(fetched_again); }

async fn fetched_again(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(RefusesOnce { record: IDENTITIES, read: true.into(), ..Default::default() });
    let store = linked_store_on(backend.clone()).await;
    let hi = message_from(&store, PEER, 1, text_message("hi")).await;
    let other = message_from(&store, OTHER, 2, text_message("other")).await;
    let connections = vec![vec![hi.clone(), other.clone()], vec![hi, Vec::new()], vec![other]];
    let (log, _ops, events) = start(executor, store, connections).await;
    assert_eq!(next_text(&events).await, "other");
    assert_eq!(next_text(&events).await, "hi", "and nobody is told of a lost connection");
    assert_eq!(count(&log, "signed-in open"), 2);

    assert!(matches!(next_event(&events).await, Event::ReceiveError(t) if t == CONNECTION_ENDED));
    backend.read.store(true, Ordering::Relaxed);
    assert!(matches!(next_event(&events).await, Event::ReceiveStarted));
    let opened = Instant::now();
    wait_for(&log, "signed-in open", 4).await;
    assert!(opened.elapsed() < 2 * FETCH_AGAIN, "nothing stayed the last time, so the first pause");
}

#[test]
fn messages_that_fail_once_each_come_after_the_first_pause() { on_big_stack(failures_far_apart); }

async fn failures_far_apart(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(RefusesOnce { record: IDENTITIES, read: true.into(), ..Default::default() });
    let store = linked_store_on(backend.clone()).await;
    let mut messages = Vec::new();
    for (sender, key_id) in [(PEER, 1), (OTHER, 2), (NO_PROFILE_KEY, 3), (SILENT, 4)] {
        messages.push(message_from(&store, sender, key_id, text_message(sender)).await);
    }
    let read_then_next = |pair: &[Vec<u8>]| {
        [vec![pair[0].clone()], vec![Vec::new(); 6], vec![QUEUE_EMPTY.to_vec(), pair[1].clone()]].concat()
    };
    let mut connections = vec![vec![messages[0].clone()]];
    connections.extend(messages.windows(2).map(read_then_next));
    connections.push(vec![messages[3].clone()]);
    let started = Instant::now();
    let (log, _ops, events) = start(executor, store, connections).await;
    for sender in [PEER, OTHER, NO_PROFILE_KEY, SILENT] {
        assert_eq!(next_text(&events).await, sender);
        backend.read.store(true, Ordering::Relaxed);
    }
    assert_eq!([count(&log, "ack 8 500"), count(&log, "signed-in open")], [4, 5]);
    let pauses = started.elapsed().as_secs_f32() / FETCH_AGAIN.as_secs_f32();
    assert!((4.0..10.0).contains(&pauses), "four times the first pause, not 1, 2, 4 and 8: {pauses}");
}

#[test]
fn a_storage_that_keeps_failing_makes_new_connections_rare() { on_big_stack(fetched_in_vain); }

async fn fetched_in_vain(executor: &'static LocalExecutor<'static>) {
    let backend =
        Arc::new(RefusesOnce { record: IDENTITIES, always: true, read: true.into(), ..Default::default() });
    let store = linked_store_on(backend).await;
    let hi = message_from(&store, PEER, 1, text_message("hi")).await;
    let started = Instant::now();
    let (log, _ops, events) = start(executor, store, vec![vec![hi, QUEUE_EMPTY.to_vec()]; 3]).await;
    wait_for(&log, "signed-in open", 3).await;
    assert_eq!(count(&log, "signed-in open"), 3);
    assert!(started.elapsed() >= 3 * FETCH_AGAIN, "one pause, then one twice as long");
    assert!(events.is_empty());

    let minutes = |times| fetch_again_delay(Duration::from_secs(60), times).as_secs() / 60;
    assert_eq!([0, 1, 5, 6, 100].map(minutes), [1, 2, 32, 60, 60]);
}

#[test]
fn a_message_in_hand_keeps_its_connection() { on_big_stack(in_hand_behind_one_that_stays); }

async fn in_hand_behind_one_that_stays(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(RefusesOnce { record: IDENTITIES, read: true.into(), ..Default::default() });
    let store = linked_store_on(backend).await;
    let hi = message_from(&store, OTHER, 1, text_message("hi")).await;
    let envelopes = vec![hi, group_message(&store, 2, vec![7; 32]).await];
    let server = FakeServer { group_fetch: GroupFetch::Hangs, ..FakeServer::with(vec![envelopes]) };
    let (log, _ops, _events) = start_with(server, executor, store).await;
    wait_for(&log, GROUP_CREDENTIALS, 1).await;
    futures_timer::Delay::new(2 * FETCH_AGAIN).await;
    assert_eq!(count(&log, "ack 8 500"), 1);
    assert_eq!(count(&log, "signed-in open"), 1);
}

#[test]
fn a_stop_after_a_refused_group_key_does_not_lose_it() { on_big_stack(refused_group_key); }

async fn refused_group_key(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(RefusesOnce { record: GROUP_KEYS, write: true.into(), ..Default::default() });
    let store = linked_store_on(backend.clone()).await;
    let [message, _] = messages_with_group_key(&store).await;
    let (log, _ops, events) = start(executor, store, vec![vec![message.clone()]]).await;
    assert_eq!(next_text(&events).await, "with a group key");
    wait_for(&log, "ack 8 500", 1).await;
    assert_eq!(count(&log, "ack 8 500"), 1);

    let restarted = PddbStore::new(backend.clone());
    group_key_arrives(executor, restarted, &backend.records, vec![message]).await;
}

#[test]
fn nobody_gets_a_message_while_their_group_key_cannot_be_saved() { on_big_stack(group_key_waits); }

async fn group_key_waits(executor: &'static LocalExecutor<'static>) {
    let backend =
        Arc::new(RefusesOnce { record: GROUP_KEYS, always: true, write: true.into(), ..Default::default() });
    let store = linked_store_on(backend.clone()).await;
    let [message, _] = messages_with_group_key(&store).await;
    let (log, ops, events) = start(executor, store, vec![vec![message]]).await;
    assert_eq!(next_text(&events).await, "with a group key");
    let send = InnerSend { recipient: PEER.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendError { timestamp: Some(1), .. }), "unexpected event: {event:?}");
    assert_eq!(count(&log, "PUT /v1/messages/"), 0);

    backend.write.store(false, Ordering::Relaxed);
    send_completes(&ops, &events).await;
    assert!(stored_session(&backend).await);
    assert_eq!(backend.list_keys(GROUP_KEYS).unwrap().len(), 1);
}

#[test]
fn a_contact_whose_key_cannot_be_saved_gets_no_message() { on_big_stack(key_not_saved); }

async fn key_not_saved(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(RefusesOnce { record: PEER_DEVICE, write: true.into(), ..Default::default() });
    let (log, ops, events) = start(executor, linked_store_on(backend.clone()).await, vec![]).await;
    let send = InnerSend { recipient: PEER.into(), body: "hi".into(), timestamp: 1 };
    ops.send(WorkerOp::Send(send)).await.unwrap();
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendError { timestamp: Some(1), .. }), "unexpected event: {event:?}");
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 0, "the contact has nothing");
    assert_eq!(count(&log, &format!("PUT /v1/messages/{OWN}")), 0, "and the phone is not told otherwise");

    send_completes(&ops, &events).await;
    let mut saved = backend.list_keys(IDENTITIES).unwrap();
    saved.sort();
    assert_eq!(saved, [OWN_DEVICE, PEER_DEVICE]);

    backend.write.store(true, Ordering::Relaxed);
    send_completes(&ops, &events).await;
    assert!(backend.write.load(Ordering::Relaxed), "a key that is stored is not written again");
}

#[test]
fn a_message_is_sent_though_the_key_of_the_phone_cannot_be_saved() { on_big_stack(own_key_not_saved); }

async fn own_key_not_saved(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(RefusesOnce { record: OWN_DEVICE, write: true.into(), ..Default::default() });
    let (log, ops, events) = start(executor, linked_store_on(backend.clone()).await, vec![]).await;
    send_completes(&ops, &events).await;
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 1, "the contact has it once");
    assert_eq!(count(&log, &format!("PUT /v1/messages/{OWN}")), 0, "the copy has failed");
    assert_eq!(backend.list_keys(IDENTITIES).unwrap(), [PEER_DEVICE]);
    assert!(stored_session(&backend).await, "the save after the send is made");

    send_completes(&ops, &events).await;
    assert_eq!(count(&log, &format!("PUT /v1/messages/{OWN}")), 1, "the next copy arrives");
    assert_eq!(backend.list_keys(IDENTITIES).unwrap().len(), 2);
}

#[test]
fn a_certificate_that_cannot_be_saved_stops_no_message() { on_big_stack(certificate_not_saved); }

async fn certificate_not_saved(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(RefusesOnce { record: "sender_certificate", ..Default::default() });
    let store = linked_store_on(backend.clone()).await;
    backend.delete("signal.state", "sender_certificate").unwrap();
    backend.write.store(true, Ordering::Relaxed);
    let (log, ops, events) = start(executor, store.clone(), vec![]).await;
    send_completes(&ops, &events).await;
    assert!(!backend.write.load(Ordering::Relaxed), "the new certificate was refused");
    assert!(store.sender_certificate().await.unwrap().is_none());

    send_completes(&ops, &events).await;
    assert_eq!(count(&log, &format!("PUT /v1/messages/{PEER}")), 2);
    assert_eq!(count(&log, DELIVERY_CERTIFICATE), 1, "the second message uses the same certificate");
}

#[test]
fn a_message_opened_without_the_registration_comes_again() { on_big_stack(unread_registration); }

async fn unread_registration(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(RefusesOnce { record: "registration", ..Default::default() });
    let store = linked_store_on(backend.clone()).await;
    let hi = message_from(&store, PEER, 1, text_message("hi")).await;
    let other = message_from(&store, OTHER, 2, text_message("other")).await;
    let server = FakeServer::with(vec![vec![hi.clone(), other]]);
    let log = server.log.clone();
    let (_ops, events) = start_on(executor, store.clone(), Arc::new(server), network_is_up).await;
    backend.read.store(true, Ordering::Relaxed);
    assert!(matches!(next_event(&events).await, Event::ReceiveStarted));
    assert_eq!(next_text(&events).await, "other");
    wait_for(&log, "ack 8 200", 1).await;
    assert_eq!(["ack 8 500", "ack 8 200"].map(|answer| count(&log, answer)), [1, 1]);

    let (_log, _ops, events) = start(executor, store, vec![vec![hi]]).await;
    assert_eq!(next_text(&events).await, "hi", "the server kept it and sends it again");
}

#[test]
fn only_an_error_of_the_storage_leaves_a_message_on_the_server() {
    let store = PddbStore::new(Arc::new(Refuses { records: Default::default(), refused: |_, _| true }));
    let key = IdentityKeyPair::generate(&mut rand::rng());
    let peer = ProtocolAddress::new(PEER.into(), DeviceId::new(1).unwrap());
    let failed =
        || block_on(store.aci_protocol_store().save_identity(&peer, key.identity_key())).unwrap_err();
    assert!(storage_failed(&failed().into()));
    assert!(storage_failed(&SealedSenderDecryptionError::from(failed()).into()));

    let damaged = || SignalProtocolError::InvalidState("session", "damaged".into());
    assert!(!storage_failed(&damaged().into()));
    assert!(!storage_failed(&SealedSenderDecryptionError::from(damaged()).into()));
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

const OTHER: &str = "00000000-0000-4000-8000-00000000000e";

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

async fn stop_before_save(
    executor: &'static LocalExecutor<'static>,
    records: &Arc<MockBackend>,
    envelope: Vec<u8>,
    expected: &str,
) {
    let backend = Arc::new(StopsBeforeSession { records: records.clone(), ..Default::default() });
    let store = PddbStore::new(backend.clone());
    let (log, _ops, events) = start(executor, store, vec![vec![envelope]]).await;
    assert_eq!(next_text(&events).await, expected);
    let end = Instant::now() + Duration::from_secs(30);
    while !*backend.stopped.lock().unwrap() && Instant::now() < end {
        futures_timer::Delay::new(Duration::from_millis(10)).await;
    }
    assert!(*backend.stopped.lock().unwrap(), "the worker was about to write the session");
    futures_timer::Delay::new(Duration::from_millis(1500)).await;
    assert_eq!(count(&log, "ack 8 200"), 0, "the server keeps the message and will send it again");
}

#[test]
fn a_stop_before_a_new_session_is_written_loses_no_message() { on_big_stack(stop_in_new_session); }

async fn stop_in_new_session(executor: &'static LocalExecutor<'static>) {
    let records = Arc::new(MockBackend::new());
    let store = linked_store_on(records.clone()).await;
    let [first, second] =
        messages_from(&store, PEER, 1, ["first", "second"].map(text_message)).await.try_into().unwrap();
    let last = message_from(&store, OTHER, 2, text_message("from another")).await;
    stop_before_save(executor, &records, first.clone(), "first").await;
    assert!(records.list_keys(SESSIONS).unwrap().is_empty(), "the session is lost");
    assert!(records.get("signal.protocol.aci.kyber_prekey", "1").unwrap().is_some(), "its prekey is not");

    let restarted = PddbStore::new(records.clone());
    let envelopes = vec![first.clone(), second, first, last];
    let (_log, _ops, events) = start(executor, restarted, vec![envelopes]).await;
    assert_eq!(next_text(&events).await, "first", "sent again, it can be read");
    assert_eq!(next_text(&events).await, "second");
    assert_eq!(next_text(&events).await, "from another", "a message that was read is not shown twice");
}

#[test]
fn a_stop_while_a_group_is_fetched_loses_no_message() { on_big_stack(stop_in_group_fetch); }

async fn stop_in_group_fetch(executor: &'static LocalExecutor<'static>) {
    let records = Arc::new(MockBackend::new());
    let store = linked_store_on(records.clone()).await;
    let envelopes = vec![
        message_from(&store, OTHER, 1, text_message("hi")).await,
        group_message(&store, 2, vec![7; 32]).await,
    ];
    let server = FakeServer { group_fetch: GroupFetch::Hangs, ..FakeServer::with(vec![envelopes.clone()]) };
    let (log, _ops, events) = start_with(server, executor, store).await;
    assert_eq!(next_text(&events).await, "hi");
    wait_for(&log, GROUP_CREDENTIALS, 1).await;
    futures_timer::Delay::new(Duration::from_millis(2500)).await;
    assert!(records.list_keys(SESSIONS).unwrap().is_empty(), "nothing is saved while a message is in hand");
    assert_eq!(count(&log, "ack 8"), 0);

    let server = FakeServer { group_fetch: GroupFetch::Fails, ..FakeServer::with(vec![envelopes]) };
    let restarted = PddbStore::new(records);
    let (log, _ops, events) = start_with(server, executor, restarted).await;
    assert_eq!(next_text(&events).await, "hi");
    assert_eq!(next_text(&events).await, "group");
    wait_for(&log, "ack 8 200", 2).await;
    assert_eq!(count(&log, "ack 8 200"), 2);
}

type Records = std::collections::HashMap<(String, String), Vec<u8>>;

#[derive(Debug, Default)]
struct KeepsStates {
    now: Mutex<Records>,
    after_each_change: Mutex<Vec<Records>>,
}

impl KeepsStates {
    fn change(&self, change: impl FnOnce(&mut Records)) -> Result<(), presage_store_pddb::Error> {
        let mut now = self.now.lock().unwrap();
        change(&mut now);
        self.after_each_change.lock().unwrap().push(now.clone());
        Ok(())
    }
}

impl KvBackend for KeepsStates {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, presage_store_pddb::Error> {
        Ok(self.now.lock().unwrap().get(&(dict.into(), key.into())).cloned())
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), presage_store_pddb::Error> {
        self.change(|records| drop(records.insert((dict.into(), key.into()), value.into())))
    }

    fn delete(&self, dict: &str, key: &str) -> Result<(), presage_store_pddb::Error> {
        self.change(|records| drop(records.remove(&(dict.into(), key.into()))))
    }

    fn delete_dict(&self, dict: &str) -> Result<(), presage_store_pddb::Error> {
        self.change(|records| records.retain(|(d, _), _| d != dict))
    }

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, presage_store_pddb::Error> {
        let now = self.now.lock().unwrap();
        Ok(now.keys().filter(|(d, _)| d == dict).map(|(_, key)| key.clone()).collect())
    }
}

#[test]
fn a_stop_in_a_send_to_another_loses_no_message_in_hand() { on_big_stack(stops_beside_a_send); }

async fn stops_beside_a_send(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(KeepsStates::default());
    let store = linked_store_on(backend.clone()).await;
    let group = group_message(&store, 2, vec![7; 32]).await;
    let last = message_from(&store, AFTER_IT, 3, text_message("last")).await;
    let server = FakeServer { group_fetch: GroupFetch::Hangs, ..FakeServer::with(vec![vec![group.clone()]]) };
    let (log, ops, events) = start_with(server, executor, store).await;
    wait_for(&log, GROUP_CREDENTIALS, 1).await;
    wait_for(&log, "PUT /v2/keys?identity=PNI", 1).await;
    futures_timer::Delay::new(Duration::from_millis(300)).await;
    backend.after_each_change.lock().unwrap().clear();
    send_to_completes(OTHER, &ops, &events).await;
    futures_timer::Delay::new(Duration::from_millis(1500)).await;
    assert_eq!(count(&log, "ack 8"), 0);

    let states = std::mem::take(&mut *backend.after_each_change.lock().unwrap());
    assert_eq!(states.len(), 4, "the key and the session of the contact, then those for the copy");
    for (stop, records) in states.into_iter().enumerate() {
        let restarted = PddbStore::new(Arc::new(KeepsStates { now: records.into(), ..Default::default() }));
        let envelopes = vec![vec![group.clone(), last.clone()]];
        let server = FakeServer { group_fetch: GroupFetch::Fails, ..FakeServer::with(envelopes) };
        let (_log, _ops, events) = start_with(server, executor, restarted).await;
        assert_eq!(next_text(&events).await, "group", "after change {stop}");
        assert_eq!(next_text(&events).await, "last");
    }
}

#[test]
fn a_stop_in_a_send_neither_repeats_nor_loses_a_message() { on_big_stack(stops_after_a_shown_message); }

async fn stops_after_a_shown_message(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(KeepsStates::default());
    let store = linked_store_on(backend.clone()).await;
    let [hi, next] =
        messages_from(&store, PEER, 1, ["hi", "next"].map(text_message)).await.try_into().unwrap();
    {
        let (log, _ops, _events) = start(executor, PddbStore::new(backend.clone()), vec![]).await;
        wait_for(&log, "PUT /v2/keys?identity=PNI", 1).await;
    }
    let (_log, ops, events) = start(executor, store, vec![vec![hi.clone()]]).await;
    assert_eq!(next_text(&events).await, "hi");
    backend.after_each_change.lock().unwrap().clear();
    send_to_completes(OTHER, &ops, &events).await;

    let states = std::mem::take(&mut *backend.after_each_change.lock().unwrap());
    assert_eq!(states.len(), 6, "the session and the used key of the message, then the four of the send");
    for (stop, records) in states.into_iter().enumerate() {
        let restarted = PddbStore::new(Arc::new(KeepsStates { now: records.into(), ..Default::default() }));
        let envelopes = vec![vec![hi.clone(), next.clone()]];
        let (_log, _ops, events) = start(executor, restarted, envelopes).await;
        assert_eq!(next_text(&events).await, "next", "after change {stop}");
    }
}

#[test]
fn a_message_is_saved_and_answered_before_the_next_send() { on_big_stack(answered_before_a_send); }

async fn answered_before_a_send(executor: &'static LocalExecutor<'static>) {
    let backend = Arc::new(LogsSessions::default());
    let store = linked_store_on(backend.clone()).await;
    let hi = message_from(&store, PEER, 1, text_message("hi")).await;
    let server = FakeServer { log: backend.log.clone(), ..FakeServer::with(vec![vec![hi]]) };
    let (log, ops, events) = start_with(server, executor, store).await;
    assert_eq!(next_text(&events).await, "hi");
    send_to_completes(OTHER, &ops, &events).await;
    let log = log.lock().unwrap();
    let place = |text: &str| log.iter().position(|line| line.contains(text)).unwrap();
    let message = place(&format!("PUT /v1/messages/{OTHER}"));
    assert!(place(WRITTEN) < place("ack 8 200") && place("ack 8 200") < message, "{log:?}");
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
    stop_before_save(executor, &records, second.clone(), "second").await;
    assert!(records.get(SESSIONS, PEER).unwrap().unwrap() == before, "the stored session is behind");

    let restarted = PddbStore::new(records);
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
fn a_reply_carries_the_timer_of_a_sender_whose_profile_cannot_be_read() {
    on_big_stack(|e| timer_of_a_reply(e, NO_PROFILE_KEY, None, "timer Some(60) version Some(2)"));
}

#[test]
fn a_reply_to_someone_first_seen_in_a_group_does_not_carry_its_timer() {
    on_big_stack(|e| timer_of_a_reply(e, REFUSES_SEALED, Some(vec![9; 32]), "timer None version Some(0)"));
}

async fn timer_of_a_reply(
    executor: &'static LocalExecutor<'static>,
    sender: &str,
    master_key: Option<Vec<u8>>,
    expected: &str,
) {
    let store = linked_store().await;
    let group = |key| GroupContextV2 { master_key: Some(key), revision: Some(0), ..Default::default() };
    let message = DataMessage {
        body: Some("hi".into()),
        timestamp: Some(1),
        profile_key: Some(vec![1; 32]),
        expire_timer: Some(60),
        expire_timer_version: Some(2),
        group_v2: master_key.map(group),
        ..Default::default()
    };
    let content = Content { data_message: Some(message), ..Default::default() };
    let envelope = message_from(&store, sender, 1, content).await;
    let server = FakeServer { group_fetch: GroupFetch::Fails, ..FakeServer::with(vec![vec![envelope]]) };
    let (log, ops, events) = start_with(server, executor, store.clone()).await;
    assert_eq!(next_text(&events).await, "hi");
    let id = ServiceId::parse_from_service_id_string(sender).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while store.contact_by_id(&id).await.unwrap().is_none() && Instant::now() < end {
        futures_timer::Delay::new(Duration::from_millis(10)).await;
    }
    store.aci_protocol_store().delete_all_sessions(&id).await.unwrap();
    send_to_completes(sender, &ops, &events).await;

    println!("{}", log.lock().unwrap().join("\n"));
    assert_eq!(count(&log, &format!("to {sender} {expected}")), 1);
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
    let event = next_event(&events).await;
    assert!(matches!(event, Event::SendUnconfirmed { timestamp: 1 }), "unexpected event: {event:?}");
}
