use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use futures_lite::future::block_on;
use presage::libsignal_service::protocol::{DeviceId, ProtocolAddress, SessionRecord, SessionStore};
use presage::store::Store;
use prost::Message;
use xous_pddb_ipc::api::VPAGE_SIZE as PAGE;

use crate::absent_test::DAMAGED_READS;
use crate::write_record::write_record;
use crate::{Error, KvBackend, MockBackend, PddbStore};

#[derive(Debug)]
struct FailingStore {
    records: MockBackend,
    changes_left: Mutex<usize>,
}

impl FailingStore {
    fn new() -> Self { Self { records: MockBackend::new(), changes_left: Mutex::new(usize::MAX) } }

    fn fail_after(&self, changes: usize) { *self.changes_left.lock().unwrap() = changes; }

    fn repair(&self) { self.fail_after(usize::MAX); }

    fn change(&self) -> Result<&MockBackend, Error> {
        let mut left = self.changes_left.lock().unwrap();
        *left = left.checked_sub(1).ok_or_else(|| Error::backend("no more changes"))?;
        Ok(&self.records)
    }

    fn changes_of(&self, f: impl FnOnce()) -> usize {
        self.repair();
        f();
        usize::MAX - *self.changes_left.lock().unwrap()
    }
}

struct Handle<'a> {
    store: &'a FailingStore,
    dict: &'a str,
    key: &'a str,
    pos: usize,
}

impl io::Write for Handle<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let records = self.store.change().map_err(io::Error::other)?;
        let mut record = records.get(self.dict, self.key).map_err(io::Error::other)?.unwrap();
        let piece = &buf[..buf.len().min(PAGE)];
        let end = self.pos + piece.len();
        record.resize(record.len().max(end), 0);
        record[self.pos..end].copy_from_slice(piece);
        records.put(self.dict, self.key, &record).map_err(io::Error::other)?;
        self.pos = end;
        Ok(piece.len())
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

impl KvBackend for FailingStore {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, Error> { self.records.get(dict, key) }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> {
        let handle = || Handle { store: self, dict, key, pos: 0 };
        let stored = self.get(dict, key)?.map(|record| {
            let reserved = record.len().next_multiple_of(PAGE);
            (handle(), record.len() as u64, reserved as u64)
        });
        let exists = stored.is_some();
        let create = || {
            if exists {
                self.delete(dict, key)?;
            }
            self.change()?.put(dict, key, b"")?;
            Ok(handle())
        };
        write_record(stored, PAGE as u64, create, value)
    }

    fn delete(&self, dict: &str, key: &str) -> Result<(), Error> { self.change()?.delete(dict, key) }

    fn delete_dict(&self, dict: &str) -> Result<(), Error> { self.change()?.delete_dict(dict) }

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, Error> { self.records.list_keys(dict) }
}

fn states_when_cut(old: Option<usize>, new: usize) -> Vec<Option<Vec<u8>>> {
    let new = vec![b'n'; new];
    let filled = || {
        let store = FailingStore::new();
        if let Some(len) = old {
            store.put("d", "k", &vec![b'o'; len]).unwrap();
        }
        store
    };
    let store = filled();
    let changes = store.changes_of(|| store.put("d", "k", &new).unwrap());
    let cut_after = |changes| {
        let store = filled();
        store.fail_after(changes);
        assert!(store.put("d", "k", &new).is_err(), "cut after {changes}");
        let state = store.get("d", "k").unwrap();
        store.repair();
        store.put("d", "k", &new).unwrap();
        assert_eq!(store.get("d", "k").unwrap().as_ref(), Some(&new), "repaired after {changes}");
        state
    };
    (0..changes).map(cut_after).collect()
}

fn new_then_old(new: usize, old: usize) -> Option<Vec<u8>> {
    Some([vec![b'n'; new], vec![b'o'; old]].concat())
}

#[test]
fn a_cut_overwrite_leaves_new_pages_before_old_ones() {
    assert_eq!(states_when_cut(Some(PAGE), PAGE), [new_then_old(0, PAGE)]);
    assert_eq!(
        states_when_cut(Some(2 * PAGE + 5), 2 * PAGE + 9),
        [new_then_old(0, 2 * PAGE + 5), new_then_old(PAGE, PAGE + 5), new_then_old(2 * PAGE, 5)]
    );
}

#[test]
fn a_cut_replacement_leaves_the_old_record_none_or_the_front_of_the_new() {
    assert_eq!(states_when_cut(None, 9), [None, new_then_old(0, 0)]);
    assert_eq!(states_when_cut(Some(5), 9), [new_then_old(0, 5), None, new_then_old(0, 0)]);
    assert_eq!(states_when_cut(Some(2 * PAGE), PAGE), [new_then_old(0, 2 * PAGE), None, new_then_old(0, 0)]);
    assert_eq!(
        states_when_cut(Some(PAGE), PAGE + 1),
        [new_then_old(0, PAGE), None, new_then_old(0, 0), new_then_old(PAGE, 0)]
    );
}

#[derive(Message)]
struct ArchivedSessions {
    #[prost(bytes = "vec", repeated, tag = "2")]
    previous: Vec<Vec<u8>>,
}

fn session(fill: u8, len: usize) -> SessionRecord {
    let record = ArchivedSessions { previous: vec![vec![fill; len]] };
    SessionRecord::deserialize(&record.encode_to_vec()).unwrap()
}

#[test]
fn sessions_cut_after_any_change_are_saved_by_the_next_flush() {
    let _alone = DAMAGED_READS.lock().unwrap_or_else(PoisonError::into_inner);
    let peers = [("small", 100), ("large", 3 * PAGE)]
        .map(|(name, len)| (ProtocolAddress::new(name.into(), DeviceId::new(1).unwrap()), len));
    let store_all = |store: &PddbStore, fill| {
        for (address, len) in &peers {
            let mut keys = store.aci_protocol_store();
            block_on(keys.store_session(address, &session(fill, *len))).unwrap();
        }
    };
    let changed = || {
        let storage = Arc::new(FailingStore::new());
        let store = PddbStore::new(storage.clone());
        store_all(&store, b'o');
        store.flush_sessions().unwrap();
        store_all(&store, b'n');
        (storage, store)
    };
    let load_after_restart = |storage: &Arc<FailingStore>, address| {
        let keys = PddbStore::new(storage.clone()).aci_protocol_store();
        block_on(keys.load_session(address)).unwrap()
    };

    let (storage, store) = changed();
    let changes = storage.changes_of(|| assert_eq!(store.flush_sessions().unwrap(), 2));
    assert_eq!(changes, 3 + 4, "the small record is replaced, the large one overwritten");
    for cut in 0..changes {
        let (storage, store) = changed();
        storage.fail_after(cut);
        assert!(store.flush_sessions().is_err(), "cut after {cut}");
        assert!(store.session_dirty_len() > 0, "cut after {cut}");
        for (address, _) in &peers {
            load_after_restart(&storage, address);
        }

        storage.repair();
        store.flush_sessions().unwrap();
        assert_eq!(store.session_dirty_len(), 0, "cut after {cut}");
        for (address, len) in &peers {
            let stored = load_after_restart(&storage, address).unwrap().serialize().unwrap();
            assert_eq!(stored, session(b'n', *len).serialize().unwrap(), "cut after {cut}");
        }
    }
}
