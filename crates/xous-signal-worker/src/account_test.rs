use presage::libsignal_service::prelude::MasterKey;
use presage::libsignal_service::transport::{
    BasicAuth, HeaderMap, HttpClient, HttpError, HttpRequest, HttpResponse, WebSocketChannels,
};
use presage::store::{StateStore, Store};
use presage_store_pddb::{Error, KvBackend, MockBackend};

use super::*;

fn start(
    store: PddbStore,
    http: impl HttpClient + Send + Sync + 'static,
) -> (Sender<Cmd>, Receiver<Event>, JoinHandle<()>) {
    let (cmd_tx, cmd_rx) = async_channel::bounded(16);
    let (event_tx, events) = async_channel::bounded(16);
    let run = move || worker_main(store, Arc::new(http), cmd_rx, event_tx);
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
struct Unreadable(MockBackend);

impl KvBackend for Unreadable {
    fn get(&self, _: &str, _: &str) -> Result<Option<Vec<u8>>, Error> { Err(Error::Backend("broken".into())) }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> { self.0.put(dict, key, value) }

    fn delete(&self, dict: &str, key: &str) -> Result<(), Error> { self.0.delete(dict, key) }

    fn delete_dict(&self, dict: &str) -> Result<(), Error> { self.0.delete_dict(dict) }

    fn list_keys(&self, _: &str) -> Result<Vec<String>, Error> { Err(Error::Backend("broken".into())) }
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
