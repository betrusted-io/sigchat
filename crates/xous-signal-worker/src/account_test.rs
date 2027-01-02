use std::sync::atomic::{AtomicUsize, Ordering};

use base64::prelude::*;
use presage::libsignal_service::prelude::{MasterKey, ProtobufMessage};
use presage::libsignal_service::proto::{
    ProvisionMessage, ProvisioningAddress, WebSocketMessage, WebSocketRequestMessage,
    web_socket_message::Type,
};
use presage::libsignal_service::protocol::{IdentityKeyPair, PublicKey};
use presage::libsignal_service::provisioning::ProvisioningCipher;
use presage::libsignal_service::transport::{
    BasicAuth, HeaderMap, HttpClient, HttpError, HttpRequest, HttpResponse, WebSocketChannels, WsFrame,
};
use presage::store::{StateStore, Store};
use presage_store_pddb::{Error, KvBackend, MockBackend, NoBackend};

use super::*;

fn start(
    store: PddbStore,
    http: impl HttpClient + Send + Sync + 'static,
) -> (Sender<Cmd>, Receiver<Event>, JoinHandle<()>) {
    let (cmd_tx, cmd_rx) = async_channel::bounded(16);
    let (event_tx, events) = async_channel::bounded(16);
    let run = move || worker_main(store, Arc::new(http), network_is_up, cmd_rx, event_tx);
    let worker = thread::Builder::new().stack_size(8 * 1024 * 1024).spawn(run).unwrap();
    (cmd_tx, events, worker)
}

struct LateWriter {
    store: PddbStore,
    connecting: Sender<()>,
}

#[async_trait::async_trait(?Send)]
impl HttpClient for LateWriter {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> { unreachable!() }

    async fn connect_websocket(
        &self,
        _: url::Url,
        _: HeaderMap,
        _: Option<BasicAuth>,
    ) -> Result<WebSocketChannels, HttpError> {
        self.connecting.try_send(()).unwrap();
        self.connecting.closed().await;
        self.store.store_master_key(Some(&MasterKey::from_slice(&[1; 32]).unwrap())).await.unwrap();
        Err(HttpError::Network("too late".into()))
    }
}

#[test]
fn nothing_is_written_after_a_logout() {
    let mut store = block_on(send_test::linked_store());
    let (connecting, connects) = async_channel::unbounded();
    let (cmd_tx, events, _worker) = start(store.clone(), LateWriter { store: store.clone(), connecting });
    assert!(matches!(events.recv_blocking().unwrap(), Event::LinkComplete { .. }));
    cmd_tx.send_blocking(Cmd::StartReceive).unwrap();
    connects.recv_blocking().unwrap();

    cmd_tx.send_blocking(Cmd::Logout).unwrap();
    assert!(matches!(block_on(send_test::next_event(&events)), Event::LoggedOut));
    block_on(store.clear()).unwrap();

    drop(connects);
    thread::sleep(Duration::from_millis(600));
    assert!(!store.has_account_state().unwrap(), "a write came after the wipe");
}

#[test]
fn a_logout_during_a_link_is_answered() {
    let store = PddbStore::with_mock_backend();
    let (connecting, connects) = async_channel::unbounded();
    let (cmd_tx, events, _worker) = start(store.clone(), LateWriter { store: store.clone(), connecting });
    cmd_tx.send_blocking(Cmd::LinkDevice { device_name: "test".into() }).unwrap();
    connects.recv_blocking().unwrap();

    cmd_tx.send_blocking(Cmd::Logout).unwrap();
    let event = block_on(send_test::next_event(&events));
    assert!(matches!(event, Event::LoggedOut), "unexpected event: {event:?}");
    drop(connects);
    thread::sleep(Duration::from_millis(600));
    assert!(!store.has_account_state().unwrap(), "a write came after the wipe");
}

#[derive(Debug, Default)]
struct Unreadable(MockBackend, AtomicUsize);

impl KvBackend for Unreadable {
    fn get(&self, _: &str, _: &str) -> Result<Option<Vec<u8>>, Error> {
        self.1.fetch_add(1, Ordering::Relaxed);
        Err(Error::Backend("not yet registered".into()))
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> { self.0.put(dict, key, value) }

    fn delete(&self, dict: &str, key: &str) -> Result<(), Error> { self.0.delete(dict, key) }

    fn delete_dict(&self, dict: &str) -> Result<(), Error> { self.0.delete_dict(dict) }

    fn list_keys(&self, _: &str) -> Result<Vec<String>, Error> { Err(Error::Backend("broken".into())) }
}

#[derive(Debug, Default)]
struct Locked(MockBackend);

impl KvBackend for Locked {
    fn get(&self, _: &str, _: &str) -> Result<Option<Vec<u8>>, Error> { Err(Error::Backend("locked".into())) }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> { self.0.put(dict, key, value) }

    fn delete(&self, dict: &str, key: &str) -> Result<(), Error> { self.0.delete(dict, key) }

    fn delete_dict(&self, dict: &str) -> Result<(), Error> { self.0.delete_dict(dict) }

    fn list_keys(&self, _: &str) -> Result<Vec<String>, Error> { Ok(Vec::new()) }
}

#[test]
fn a_link_over_a_locked_storage_deletes_no_account() {
    let backend = Arc::new(Locked::default());
    backend.put("signal.state", "registration", b"account").unwrap();
    let (connecting, connects) = async_channel::unbounded();
    let http = LateWriter { store: PddbStore::with_mock_backend(), connecting };
    let (cmd_tx, events, _worker) = start(PddbStore::new(backend.clone()), http);

    cmd_tx.send_blocking(Cmd::LinkDevice { device_name: "test".into() }).unwrap();
    assert!(matches!(events.recv_blocking().unwrap(), Event::LinkError(_)));
    cmd_tx.send_blocking(Cmd::GetAccountInfo).unwrap();
    assert!(matches!(events.recv_blocking().unwrap(), Event::AccountInfo(Err(_))));
    assert_eq!(backend.0.list_keys("signal.state").unwrap(), ["registration"]);
    assert!(connects.is_empty(), "the link went to the server");
}

#[test]
fn no_link_starts_over_a_store_that_cannot_be_read() {
    let backend = Arc::new(Unreadable::default());
    backend.put("signal.state", "registration", b"account").unwrap();
    let store = PddbStore::new(backend.clone());
    let (connecting, connects) = async_channel::unbounded();
    let (cmd_tx, events, _worker) = start(store.clone(), LateWriter { store, connecting });

    cmd_tx.send_blocking(Cmd::LinkDevice { device_name: "test".into() }).unwrap();
    assert!(matches!(events.recv_blocking().unwrap(), Event::LinkError(_)));
    assert!(connects.is_empty(), "the link went to the server");
    assert_eq!(backend.0.list_keys("signal.state").unwrap(), ["registration"]);
}

struct RefusesTheLink {
    scanned: Receiver<String>,
}

#[async_trait::async_trait(?Send)]
impl HttpClient for RefusesTheLink {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        Err(HttpError::Network("five devices already".into()))
    }

    async fn connect_websocket(
        &self,
        _: url::Url,
        _: HeaderMap,
        _: Option<BasicAuth>,
    ) -> Result<WebSocketChannels, HttpError> {
        let (outgoing, from_client) = async_channel::unbounded();
        let (to_client, incoming) = async_channel::unbounded();
        let scanned = self.scanned.clone();
        let phone = move || {
            let put = |path: &str, body| {
                let request = WebSocketRequestMessage {
                    verb: Some("PUT".into()),
                    path: Some(path.into()),
                    id: Some(1),
                    body: Some(body),
                    ..Default::default()
                };
                let message = WebSocketMessage {
                    r#type: Some(Type::Request.into()),
                    request: Some(request),
                    ..Default::default()
                };
                to_client.send_blocking(Ok(WsFrame::Binary(message.encode_to_vec()))).unwrap();
            };
            put("/v1/address", ProvisioningAddress { address: Some("test".into()) }.encode_to_vec());
            let Ok(url) = scanned.recv_blocking() else { return };
            put("/v1/message", account_for(&url));
            while from_client.recv_blocking().is_ok() {}
        };
        thread::spawn(phone);
        Ok(WebSocketChannels { outgoing, incoming })
    }
}

fn account_for(url: &str) -> Vec<u8> {
    let mut rng = rand::rng();
    let url = url::Url::parse(url).unwrap();
    let key = url.query_pairs().find(|(name, _)| name == "pub_key").unwrap().1.into_owned();
    let key = BASE64_STANDARD_NO_PAD.decode(key.trim_end_matches('=')).unwrap();
    let (aci, pni) = (IdentityKeyPair::generate(&mut rng), IdentityKeyPair::generate(&mut rng));
    let message = ProvisionMessage {
        aci_identity_key_public: Some(aci.public_key().serialize().to_vec()),
        aci_identity_key_private: Some(aci.private_key().serialize().to_vec()),
        pni_identity_key_public: Some(pni.public_key().serialize().to_vec()),
        pni_identity_key_private: Some(pni.private_key().serialize().to_vec()),
        number: Some("+15555550100".into()),
        provisioning_code: Some("code".into()),
        profile_key: Some(vec![1; 32]),
        ..Default::default()
    };
    let cipher = ProvisioningCipher::from_public(PublicKey::deserialize(&key).unwrap());
    cipher.encrypt(&mut rng, message).unwrap().encode_to_vec()
}

#[test]
fn a_link_that_failed_after_the_scan_can_be_tried_again() {
    let store = PddbStore::with_mock_backend();
    let (scan, scanned) = async_channel::unbounded();
    let (cmd_tx, events, _worker) = start(store.clone(), RefusesTheLink { scanned });
    for _ in 0..2 {
        cmd_tx.send_blocking(Cmd::LinkDevice { device_name: "test".into() }).unwrap();
        match events.recv_blocking().unwrap() {
            Event::LinkUrl(url) => scan.send_blocking(url).unwrap(),
            other => panic!("unexpected event: {other:?}"),
        }
        match events.recv_blocking().unwrap() {
            Event::LinkError(e) => assert!(e.contains("five devices already"), "{e}"),
            other => panic!("unexpected event: {other:?}"),
        }
    }
    cmd_tx.send_blocking(Cmd::GetAccountInfo).unwrap();
    assert!(matches!(events.recv_blocking().unwrap(), Event::AccountInfo(Ok(None))));
    assert!(!store.has_account_state().unwrap());
}

#[test]
fn an_account_that_cannot_be_read_is_not_a_missing_one() {
    let (connecting, _connects) = async_channel::unbounded();
    let empty = PddbStore::with_mock_backend();
    let http = LateWriter { store: empty.clone(), connecting: connecting.clone() };
    let (cmd_tx, events, _worker) = start(empty, http);
    cmd_tx.send_blocking(Cmd::GetAccountInfo).unwrap();
    assert!(matches!(events.recv_blocking().unwrap(), Event::AccountInfo(Ok(None))));

    let backend = Arc::new(Unreadable::default());
    let broken = PddbStore::new(backend.clone());
    let (cmd_tx, events, _worker) = start(broken.clone(), LateWriter { store: broken, connecting });
    cmd_tx.send_blocking(Cmd::GetAccountInfo).unwrap();
    let event = events.recv_blocking().unwrap();
    assert!(matches!(event, Event::AccountInfo(Err(_))), "unexpected event: {event:?}");
    assert_eq!(backend.1.load(Ordering::Relaxed), 11, "ten tries at the start, one for the question");
}

#[test]
fn without_a_storage_there_is_no_link() {
    let store = PddbStore::new(Arc::new(NoBackend));
    let (connecting, connects) = async_channel::unbounded();
    let (cmd_tx, events, _worker) = start(store.clone(), LateWriter { store, connecting });
    cmd_tx.send_blocking(Cmd::GetAccountInfo).unwrap();
    assert!(matches!(events.recv_blocking().unwrap(), Event::AccountInfo(Err(_))));
    cmd_tx.send_blocking(Cmd::LinkDevice { device_name: "test".into() }).unwrap();
    assert!(matches!(events.recv_blocking().unwrap(), Event::LinkError(_)));
    assert!(connects.is_empty(), "the link went to the server");
}
