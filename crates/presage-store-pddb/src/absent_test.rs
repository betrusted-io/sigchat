use std::fmt::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_lite::future::block_on;
use presage::libsignal_service::pre_keys::{KyberPreKeyStoreExt, PreKeysStore};
use presage::libsignal_service::prelude::{MasterKey, ProfileKey, SessionStoreExt, Uuid};
use presage::libsignal_service::protocol::*;
use presage::model::{contacts::Contact, groups::Group};
use presage::store::{ContentsStore, StateStore, Store};
use rand::{RngCore, SeedableRng, rngs::StdRng};
use tracing::field::{Field, Visit};
use tracing::span;

use crate::IdentityType::{Aci, Pni};
use crate::protocol::session_store::{SessionBundle, serialize_session_bundle};
use crate::protocol::{
    dict_identity, dict_kyber_prekey, dict_prekey_bundle, dict_sender_key, dict_session, dict_signed_prekey,
};
use crate::{Error, KvBackend, MockBackend, PddbStore, state};

// A damaged read in a thread that does not listen can switch the warning off for the whole process.
pub(crate) static DAMAGED_READS: Mutex<()> = Mutex::new(());

const PEER: &str = "00000000-0000-4000-8000-000000000003";
const GROUP: [u8; 32] = [7; 32];
const KINDS: [Kind; 9] = [
    Kind::Session,
    Kind::Certificate,
    Kind::OneTime,
    Kind::Signed,
    Kind::LastResort,
    Kind::Kyber,
    Kind::ProfileKey,
    Kind::Contact,
    Kind::Group,
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Session,
    Certificate,
    OneTime,
    Signed,
    LastResort,
    Kyber,
    ProfileKey,
    Contact,
    Group,
}

impl Kind {
    fn place(self) -> (String, &'static str) {
        match self {
            Kind::Session => (dict_session(Aci), PEER),
            Kind::Certificate => (state::DICT.into(), "sender_certificate"),
            Kind::OneTime => (dict_prekey_bundle(Aci), "all"),
            Kind::Signed => (dict_signed_prekey(Aci), "5"),
            Kind::LastResort => (dict_kyber_prekey(Aci), "6"),
            Kind::Kyber => (dict_kyber_prekey(Aci), "7"),
            Kind::ProfileKey => ("signal.profile_keys".into(), PEER),
            Kind::Contact => ("signal.contacts".into(), PEER),
            Kind::Group => {
                ("signal.groups".into(), "0707070707070707070707070707070707070707070707070707070707070707")
            }
        }
    }
}

#[derive(Debug, Default)]
struct Storage {
    records: MockBackend,
    unreadable: AtomicBool,
    damaged_page: Mutex<Option<(String, String)>>,
    refuse_next_put: AtomicBool,
    changes: AtomicUsize,
}

impl Storage {
    fn change(&self) -> &MockBackend {
        self.changes.fetch_add(1, Ordering::Relaxed);
        &self.records
    }

    fn damage(&self, dict: &str, key: &str) {
        *self.damaged_page.lock().unwrap() = Some((dict.into(), key.into()));
    }

    fn is_damaged(&self, dict: &str, key: &str) -> bool {
        let damaged = self.damaged_page.lock().unwrap();
        damaged.as_ref().is_some_and(|(d, k)| (d.as_str(), k.as_str()) == (dict, key))
    }
}

impl KvBackend for Storage {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, Error> {
        if self.unreadable.load(Ordering::Relaxed) {
            return Err(Error::backend("unreadable"));
        }
        if self.is_damaged(dict, key) {
            return Err(Error::Unreadable("damaged page".into()));
        }
        self.records.get(dict, key)
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> {
        if self.refuse_next_put.swap(false, Ordering::Relaxed) {
            return Err(Error::backend("refused"));
        }
        if self.is_damaged(dict, key) {
            *self.damaged_page.lock().unwrap() = None;
        }
        self.change().put(dict, key, value)
    }

    fn delete(&self, dict: &str, key: &str) -> Result<(), Error> { self.change().delete(dict, key) }

    fn delete_dict(&self, dict: &str) -> Result<(), Error> { self.change().delete_dict(dict) }

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, Error> { self.records.list_keys(dict) }
}

#[derive(Clone, Default)]
struct Warnings(Arc<Mutex<Vec<String>>>);

struct Text(String);

impl Visit for Text {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        write!(self.0, "{field}={value:?} ").unwrap();
    }
}

impl tracing::Subscriber for Warnings {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool { true }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id { span::Id::from_u64(1) }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() <= tracing::Level::WARN {
            let mut text = Text(String::new());
            event.record(&mut text);
            self.0.lock().unwrap().push(text.0);
        }
    }

    fn enter(&self, _: &span::Id) {}

    fn exit(&self, _: &span::Id) {}
}

fn warnings_of<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
    let warnings = Warnings::default();
    let result = tracing::subscriber::with_default(warnings.clone(), f);
    let texts = warnings.0.lock().unwrap().clone();
    (result, texts)
}

fn peer() -> ProtocolAddress { ProtocolAddress::new(PEER.into(), DeviceId::new(1).unwrap()) }

fn peer_id() -> ServiceId { ServiceId::parse_from_service_id_string(PEER).unwrap() }

fn contact() -> Contact {
    Contact {
        uuid: PEER.parse().unwrap(),
        phone_number: None,
        name: "Bill".into(),
        verified: Default::default(),
        profile_key: vec![1; 32],
        expire_timer: 0,
        expire_timer_version: 1,
        inbox_position: 0,
        avatar: None,
    }
}

fn group() -> Group {
    Group {
        title: "party".into(),
        avatar: String::new(),
        disappearing_messages_timer: None,
        access_control: None,
        revision: 1,
        members: vec![],
        pending_members: vec![],
        requesting_members: vec![],
        invite_link_password: vec![],
        description: None,
    }
}

fn write(store: &PddbStore, kind: Kind) {
    let mut rng = rand::rng();
    let mut keys = store.aci_protocol_store();
    let identity = IdentityKeyPair::generate(&mut rng);
    let pair = KeyPair::generate(&mut rng);
    let kyber = |id: u32| {
        KyberPreKeyRecord::generate(kem::KeyType::Kyber1024, id.into(), identity.private_key()).unwrap()
    };
    block_on(async {
        match kind {
            Kind::Session => {
                keys.store_session(&peer(), &SessionRecord::new_fresh()).await.unwrap();
                store.flush_sessions().unwrap();
            }
            Kind::Certificate => {
                let (root, server) = (KeyPair::generate(&mut rng), KeyPair::generate(&mut rng));
                let server_cert =
                    ServerCertificate::new(1, server.public_key, &root.private_key, &mut rng).unwrap();
                let cert = SenderCertificate::new(
                    PEER.into(),
                    None,
                    pair.public_key,
                    DeviceId::new(2).unwrap(),
                    Timestamp::from_epoch_millis(1),
                    server_cert,
                    &server.private_key,
                    &mut rng,
                );
                store.save_sender_certificate(&cert.unwrap()).await.unwrap();
            }
            Kind::OneTime => {
                keys.save_pre_key(3.into(), &PreKeyRecord::new(3.into(), &pair)).await.unwrap();
            }
            Kind::Signed => {
                let signature = identity
                    .private_key()
                    .calculate_signature(&pair.public_key.serialize(), &mut rng)
                    .unwrap();
                let time = Timestamp::from_epoch_millis(1);
                let record = SignedPreKeyRecord::new(5.into(), time, &pair, &signature);
                keys.save_signed_pre_key(5.into(), &record).await.unwrap();
            }
            Kind::LastResort => {
                keys.store_last_resort_kyber_pre_key(6.into(), &kyber(6)).await.unwrap();
            }
            Kind::Kyber => keys.save_kyber_pre_key(7.into(), &kyber(7)).await.unwrap(),
            Kind::ProfileKey => {
                let key = ProfileKey::create([1; 32]);
                store.clone().upsert_profile_key(&PEER.parse().unwrap(), key).await.unwrap();
            }
            Kind::Contact => store.clone().save_contact(&contact()).await.unwrap(),
            Kind::Group => store.save_group(GROUP, group()).await.unwrap(),
        }
    })
}

fn read(storage: &Arc<Storage>, kind: Kind) -> Result<bool, String> {
    let store = PddbStore::new(storage.clone());
    let keys = store.aci_protocol_store();
    let found = |r: Result<(), SignalProtocolError>| match r {
        Ok(()) => Ok(true),
        Err(
            SignalProtocolError::InvalidPreKeyId
            | SignalProtocolError::InvalidSignedPreKeyId
            | SignalProtocolError::InvalidKyberPreKeyId,
        ) => Ok(false),
        Err(e) => Err(e.to_string()),
    };
    block_on(async {
        match kind {
            Kind::Session => keys.load_session(&peer()).await.map(|s| s.is_some()).map_err(|e| e.to_string()),
            Kind::Certificate => {
                store.sender_certificate().await.map(|c| c.is_some()).map_err(|e| e.to_string())
            }
            Kind::OneTime => found(keys.get_pre_key(3.into()).await.map(|_| ())),
            Kind::Signed => found(keys.get_signed_pre_key(5.into()).await.map(|_| ())),
            Kind::LastResort => found(keys.get_kyber_pre_key(6.into()).await.map(|_| ())),
            Kind::Kyber => found(keys.get_kyber_pre_key(7.into()).await.map(|_| ())),
            Kind::ProfileKey => {
                store.profile_key(&peer_id()).await.map(|k| k.is_some()).map_err(|e| e.to_string())
            }
            Kind::Contact => {
                store.contact_by_id(&peer_id()).await.map(|c| c.is_some()).map_err(|e| e.to_string())
            }
            Kind::Group => store.group(GROUP).await.map(|g| g.is_some()).map_err(|e| e.to_string()),
        }
    })
}

fn filled() -> Arc<Storage> {
    let storage = Arc::new(Storage::default());
    let store = PddbStore::new(storage.clone());
    for kind in KINDS {
        write(&store, kind);
    }
    let pair = KeyPair::generate(&mut rand::rng());
    let mut keys = store.aci_protocol_store();
    for id in 10..100u32 {
        block_on(keys.save_pre_key(id.into(), &PreKeyRecord::new(id.into(), &pair))).unwrap();
    }
    let session = SessionRecord::new_fresh().serialize().unwrap();
    let sessions: SessionBundle = (1..=500).map(|device| (device, session.clone())).collect();
    storage.put(&dict_session(Aci), PEER, &serialize_session_bundle(&sessions).unwrap()).unwrap();
    storage
}

fn cut(whole: &[u8], lengths: &[usize]) -> Vec<Vec<u8>> {
    let mut noise = vec![0; whole.len()];
    StdRng::seed_from_u64(1).fill_bytes(&mut noise);
    let cuts = lengths.iter().filter(|n| **n < whole.len()).map(|n| whole[..*n].to_vec());
    cuts.chain([noise]).collect()
}

fn damaged(whole: &[u8]) -> Vec<Vec<u8>> {
    let n = whole.len();
    cut(whole, &[0, 1, 2, 37, n / 4, n / 2, n - 1, 4072])
}

#[test]
fn a_damaged_record_reads_as_absent_until_the_next_write() {
    let _alone = DAMAGED_READS.lock().unwrap();
    let storage = filled();
    for kind in KINDS {
        let (dict, key) = kind.place();
        let whole = storage.get(&dict, key).unwrap().unwrap();
        for bytes in damaged(&whole) {
            let what = format!("{kind:?}, {} of {} bytes", bytes.len(), whole.len());
            storage.put(&dict, key, &bytes).unwrap();
            let (found, warnings) = warnings_of(|| read(&storage, kind));
            assert_eq!(found, Ok(false), "{what}");
            assert_eq!(warnings.len(), 1, "{what}: {warnings:?}");
            assert!(warnings[0].contains(&dict), "{what}: {warnings:?}");
            assert!(warnings[0].contains(&format!("{} bytes", bytes.len())), "{what}: {warnings:?}");
            assert!(!warnings[0].contains(PEER), "{what}: {warnings:?}");
            assert_eq!(storage.get(&dict, key).unwrap(), Some(bytes), "{what}: a read changed it");

            write(&PddbStore::new(storage.clone()), kind);
            assert_eq!(warnings_of(|| read(&storage, kind)), (Ok(true), vec![]), "{what}: written again");
        }
        storage.put(&dict, key, &whole).unwrap();
    }
}

#[test]
fn a_record_on_a_damaged_page_reads_as_absent_until_the_next_write() {
    let _alone = DAMAGED_READS.lock().unwrap();
    let storage = filled();
    for kind in KINDS {
        let (dict, key) = kind.place();
        storage.damage(&dict, key);
        let (found, warnings) = warnings_of(|| read(&storage, kind));
        assert_eq!(found, Ok(false), "{kind:?}");
        assert_eq!(warnings.len(), 1, "{kind:?}: {warnings:?}");
        assert!(warnings[0].contains(&dict) && !warnings[0].contains(PEER), "{kind:?}: {warnings:?}");

        write(&PddbStore::new(storage.clone()), kind);
        assert_eq!(warnings_of(|| read(&storage, kind)), (Ok(true), vec![]), "{kind:?}: written again");
    }
}

#[test]
fn whole_records_read_without_a_warning() {
    let storage = filled();
    for kind in KINDS {
        assert_eq!(warnings_of(|| read(&storage, kind)), (Ok(true), vec![]), "{kind:?}");
    }
    for kind in [Kind::Session, Kind::OneTime, Kind::LastResort, Kind::Kyber] {
        let (dict, key) = kind.place();
        assert!(storage.get(&dict, key).unwrap().unwrap().len() > 4072, "{kind:?} is cut at 4072");
    }
    let keys = PddbStore::new(storage.clone()).aci_protocol_store();
    block_on(async {
        assert_eq!(keys.signed_prekey_id().await.unwrap(), Some(5.into()));
        assert_eq!(keys.last_resort_kyber_prekey_id().await.unwrap(), Some(6.into()));
        assert_eq!(keys.next_pre_key_id().await.unwrap(), 100);
    });
}

#[test]
fn a_signed_prekey_cut_after_its_keys_is_still_used() {
    let storage = filled();
    let (dict, key) = Kind::Signed.place();
    let whole = storage.get(&dict, key).unwrap().unwrap();
    for length in [71, 137] {
        storage.put(&dict, key, &whole[..length]).unwrap();
        assert_eq!(read(&storage, Kind::Signed), Ok(true), "{length} of {} bytes", whole.len());
    }
}

#[test]
fn a_damaged_session_record_can_be_listed_and_deleted() {
    let _alone = DAMAGED_READS.lock().unwrap();
    let storage = filled();
    let (dict, key) = Kind::Session.place();
    let whole = storage.get(&dict, key).unwrap().unwrap();
    for bytes in damaged(&whole) {
        storage.put(&dict, key, &bytes).unwrap();
        let keys = PddbStore::new(storage.clone()).aci_protocol_store();
        block_on(async {
            assert!(keys.get_sub_device_sessions(&peer_id()).await.unwrap().is_empty());
            keys.delete_session(&peer()).await.unwrap();
            assert_eq!(keys.delete_all_sessions(&peer_id()).await.unwrap(), 0);
        });
        assert_eq!(storage.get(&dict, key).unwrap(), Some(bytes));
    }
}

#[test]
fn a_damaged_session_does_not_hide_those_of_the_other_devices() {
    let _alone = DAMAGED_READS.lock().unwrap();
    let storage = Arc::new(Storage::default());
    let whole = SessionRecord::new_fresh().serialize().unwrap();
    let sessions = SessionBundle::from([(1, whole), (2, vec![0xff; 64])]);
    storage.put(&dict_session(Aci), PEER, &serialize_session_bundle(&sessions).unwrap()).unwrap();
    let (first, second) = (peer(), ProtocolAddress::new(PEER.into(), DeviceId::new(2).unwrap()));
    let load = |store: &PddbStore, address: &ProtocolAddress| {
        let keys = store.aci_protocol_store();
        block_on(keys.load_session(address)).map(|s| s.is_some()).map_err(|e| e.to_string())
    };

    let store = PddbStore::new(storage.clone());
    let (found, warnings) = warnings_of(|| [load(&store, &first), load(&store, &second)]);
    assert_eq!(found, [Ok(true), Ok(false)]);
    assert!(warnings.iter().all(|w| w.contains("device 2") && !w.contains(PEER)), "{warnings:?}");
    let mut keys = store.aci_protocol_store();
    let devices = block_on(keys.get_sub_device_sessions(&peer_id())).unwrap();
    assert_eq!(devices, [DeviceId::new(2).unwrap()], "messages still go to the device");

    block_on(keys.store_session(&second, &SessionRecord::new_fresh())).unwrap();
    store.flush_sessions().unwrap();
    let restarted = PddbStore::new(storage);
    let (found, warnings) = warnings_of(|| [load(&restarted, &first), load(&restarted, &second)]);
    assert_eq!((found, warnings), ([Ok(true), Ok(true)], vec![]));
}

#[test]
fn the_number_of_a_damaged_prekey_stays_taken() {
    let _alone = DAMAGED_READS.lock().unwrap();
    let storage = filled();
    let whole = storage.get(&dict_signed_prekey(Aci), "5").unwrap().unwrap();
    storage.put(&dict_signed_prekey(Aci), "4", &whole).unwrap();
    for kind in [Kind::Signed, Kind::LastResort, Kind::Kyber] {
        let (dict, key) = kind.place();
        let whole = storage.get(&dict, key).unwrap().unwrap();
        for bytes in damaged(&whole) {
            storage.put(&dict, key, &bytes).unwrap();
            let keys = PddbStore::new(storage.clone()).aci_protocol_store();
            block_on(async {
                let signed = (kind != Kind::Signed).then_some(5.into());
                assert_eq!(keys.signed_prekey_id().await.unwrap(), signed, "{kind:?}");
                let last_resort = (kind != Kind::LastResort).then_some(6.into());
                assert_eq!(keys.last_resort_kyber_prekey_id().await.unwrap(), last_resort, "{kind:?}");
                let loaded = keys.load_last_resort_kyber_pre_keys().await.unwrap();
                assert_eq!(loaded.len(), last_resort.iter().count(), "{kind:?}");
                assert_eq!(keys.next_signed_pre_key_id().await.unwrap(), 6, "{kind:?}");
                assert_eq!(keys.next_pq_pre_key_id().await.unwrap(), 8, "{kind:?}");
            });
        }
        storage.put(&dict, key, &whole).unwrap();
    }
}

#[test]
fn a_storage_error_stays_an_error_and_nothing_is_written() {
    let storage = filled();
    let store = PddbStore::new(storage.clone());
    let mut keys = store.aci_protocol_store();
    block_on(keys.store_session(&peer(), &SessionRecord::new_fresh())).unwrap();
    storage.unreadable.store(true, Ordering::Relaxed);
    let before = storage.changes.load(Ordering::Relaxed);

    for kind in KINDS {
        let (found, warnings) = warnings_of(|| read(&storage, kind));
        assert!(found.as_ref().is_err_and(|e| e.contains("unreadable")), "{kind:?}: {found:?}");
        assert_eq!(warnings, Vec::<String>::new(), "{kind:?}");
    }
    let pair = KeyPair::generate(&mut rand::rng());
    block_on(async {
        assert!(keys.signed_prekey_id().await.is_err());
        assert!(keys.last_resort_kyber_prekey_id().await.is_err());
        assert!(keys.save_pre_key(3.into(), &PreKeyRecord::new(3.into(), &pair)).await.is_err());
        keys.remove_pre_key(3.into()).await.unwrap();
    });
    assert!(store.flush_sessions().is_err());
    assert_eq!(store.session_dirty_len(), 1, "the session is still to be written");
    block_on(async {
        assert!(keys.delete_session(&peer()).await.is_err());
        assert!(keys.delete_all_sessions(&peer_id()).await.is_err());
    });
    assert_eq!(storage.changes.load(Ordering::Relaxed), before, "something was written");
}

#[test]
fn a_refused_session_does_not_hold_back_another() {
    let storage = Arc::new(Storage::default());
    let store = PddbStore::new(storage.clone());
    block_on(async {
        let other = ProtocolAddress::new("other".into(), DeviceId::new(1).unwrap());
        for address in [peer(), other] {
            let mut keys = store.aci_protocol_store();
            keys.store_session(&address, &SessionRecord::new_fresh()).await.unwrap();
        }
    });
    let stored = || storage.list_keys(&dict_session(Aci)).unwrap().len();

    storage.refuse_next_put.store(true, Ordering::Relaxed);
    assert!(store.flush_sessions().is_err());
    assert_eq!((stored(), store.session_dirty_len()), (1, 1), "only the refused one is left");
    assert_eq!(store.flush_sessions().unwrap(), 1, "only the refused one is written again");
    assert_eq!((stored(), store.session_dirty_len()), (2, 0));
}

#[test]
fn a_refused_group_key_holds_back_only_the_session_of_its_sender() {
    let storage = Arc::new(Storage::default());
    let store = PddbStore::new(storage.clone());
    let mut keys = store.aci_protocol_store();
    let pair = KeyPair::generate(&mut rand::rng());
    block_on(async {
        let (group, mut rng) = (Uuid::from_u128(7), rand::rng());
        create_sender_key_distribution_message(&peer(), group, &mut keys, &mut rng).await.unwrap();
        let other = ProtocolAddress::new("other".into(), DeviceId::new(1).unwrap());
        for address in [peer(), other] {
            keys.store_session(&address, &SessionRecord::new_fresh()).await.unwrap();
        }
        keys.save_pre_key(3.into(), &PreKeyRecord::new(3.into(), &pair)).await.unwrap();
        keys.remove_pre_key(3.into()).await.unwrap();
    });
    let stored = || [dict_sender_key(Aci), dict_session(Aci)].map(|d| storage.list_keys(&d).unwrap());

    storage.refuse_next_put.store(true, Ordering::Relaxed);
    assert_eq!(store.flush_sessions().unwrap_err().to_string(), "kv backend: refused");
    assert_eq!(stored(), [vec![], vec!["other".to_string()]]);
    assert_eq!(read(&storage, Kind::OneTime), Ok(true), "the prekey is kept with the session");
    assert_eq!(store.flush_sessions().unwrap(), 1, "only the session that waited is written again");
    assert_eq!(stored().map(|names| names.len()), [1, 2]);
    assert_eq!(read(&storage, Kind::OneTime), Ok(false));
}

#[test]
fn a_send_writes_the_sessions_of_its_contact_and_needs_only_their_group_keys() {
    let storage = Arc::new(Storage::default());
    let store = PddbStore::new(storage.clone());
    let mut keys = store.aci_protocol_store();
    let other = ProtocolAddress::new("other".into(), DeviceId::new(1).unwrap());
    let step = |address: &ProtocolAddress| {
        block_on(store.aci_protocol_store().store_session(address, &SessionRecord::new_fresh()))
    };
    step(&peer()).unwrap();
    step(&other).unwrap();
    let (group, mut rng) = (Uuid::from_u128(7), rand::rng());
    block_on(create_sender_key_distribution_message(&peer(), group, &mut keys, &mut rng)).unwrap();
    let stored = || [dict_sender_key(Aci), dict_session(Aci)].map(|d| storage.list_keys(&d).unwrap());

    let sending = store.sending();
    storage.refuse_next_put.store(true, Ordering::Relaxed);
    assert!(step(&peer()).is_err(), "its group key is refused");
    assert_eq!(stored(), [Vec::<String>::new(), vec![]]);
    step(&other).unwrap();
    assert_eq!(stored(), [vec![], vec!["other".to_string()]], "the group key of the peer is left alone");
    assert_eq!(store.session_dirty_len(), 1, "the session of the peer is still to be written");
    step(&peer()).unwrap();
    assert_eq!(stored().map(|names| names.len()), [1, 2]);

    drop(sending);
    let before = storage.changes.load(Ordering::Relaxed);
    step(&peer()).unwrap();
    assert_eq!(storage.changes.load(Ordering::Relaxed), before, "outside a send it waits for the save");
}

#[test]
fn a_damaged_registration_or_identity_is_an_error() {
    let storage = Arc::new(Storage::default());
    let store = PddbStore::new(storage.clone());
    let mut rng = rand::rng();
    let (aci, pni) = (store.aci_protocol_store(), store.pni_protocol_store());
    let registration = serde_json::json!({
        "signal_servers": "Production", "device_name": "test",
        "phone_number": serde_json::to_value(phonenumber::parse(None, "+15555550100").unwrap()).unwrap(),
        "uuid": "00000000-0000-4000-8000-000000000001", "pni": "00000000-0000-4000-8000-000000000002",
        "password": "test", "device_id": 2, "registration_id": 1, "pni_registration_id": 2,
        "profile_key": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    });
    storage.put(state::DICT, "registration", registration.to_string().as_bytes()).unwrap();
    block_on(async {
        store.set_aci_identity_key_pair(IdentityKeyPair::generate(&mut rng)).await.unwrap();
        store.set_pni_identity_key_pair(IdentityKeyPair::generate(&mut rng)).await.unwrap();
        store.store_master_key(Some(&MasterKey::from_slice(&[7; 32]).unwrap())).await.unwrap();
        let key = *IdentityKeyPair::generate(&mut rng).identity_key();
        for mut keys in [aci.clone(), pni.clone()] {
            keys.save_identity(&peer(), &key).await.unwrap();
        }
    });
    let is_error = || {
        block_on(async {
            [
                store.load_registration_data().await.is_err(),
                aci.get_identity_key_pair().await.is_err(),
                pni.get_identity_key_pair().await.is_err(),
                store.fetch_master_key().await.is_err(),
                aci.get_identity(&peer()).await.is_err(),
                pni.get_identity(&peer()).await.is_err(),
            ]
        })
    };
    assert_eq!(is_error(), [false; 6]);
    let contact = |identity| {
        let dict = dict_identity(identity);
        let key = storage.list_keys(&dict).unwrap().remove(0);
        (dict, key)
    };
    let places = [
        (state::DICT.to_string(), "registration".to_string()),
        (state::DICT.to_string(), "aci_identity_key_pair".to_string()),
        (state::DICT.to_string(), "pni_identity_key_pair".to_string()),
        (state::DICT.to_string(), "master_key".to_string()),
        contact(Aci),
        contact(Pni),
    ];
    for (i, (dict, key)) in places.iter().enumerate() {
        let whole = storage.get(dict, key).unwrap().unwrap();
        let n = whole.len();
        for bytes in cut(&whole, &[0, 1, n / 2, n - 1]) {
            if key == "master_key" && bytes.len() == n {
                continue;
            }
            storage.put(dict, key, &bytes).unwrap();
            let mut expected = [false; 6];
            expected[i] = true;
            assert_eq!(is_error(), expected, "{dict} {key}, {} of {n} bytes", bytes.len());
        }
        storage.damage(dict, key);
        assert!(is_error()[i], "{dict} {key} on a damaged page");
        storage.put(dict, key, &whole).unwrap();
    }
}

#[test]
fn a_new_sender_key_replaces_a_damaged_one() {
    let _alone = DAMAGED_READS.lock().unwrap();
    let mut rng = rand::rng();
    let group = presage::libsignal_service::prelude::Uuid::from_u128(1);
    let identity = IdentityKeyPair::generate(&mut rng);
    let mut sender = InMemSignalProtocolStore::new(identity, 1).unwrap().sender_key_store;
    let storage = Arc::new(Storage::default());
    let store = PddbStore::new(storage.clone());
    let mut keys = store.aci_protocol_store();
    block_on(async {
        let new_key =
            create_sender_key_distribution_message(&peer(), group, &mut sender, &mut rng).await.unwrap();
        process_sender_key_distribution_message(&peer(), &new_key, &mut keys).await.unwrap();
        store.flush_sessions().unwrap();
        let dict = dict_sender_key(Aci);
        let key = storage.list_keys(&dict).unwrap().remove(0);
        let whole = storage.get(&dict, &key).unwrap().unwrap();
        for bytes in damaged(&whole).into_iter().map(Some).chain([None]) {
            let what = match &bytes {
                Some(bytes) => format!("{} of {} bytes", bytes.len(), whole.len()),
                None => "a damaged page".into(),
            };
            match bytes {
                Some(bytes) => storage.put(&dict, &key, &bytes).unwrap(),
                None => storage.damage(&dict, &key),
            }
            let replaced = process_sender_key_distribution_message(&peer(), &new_key, &mut keys).await;
            assert!(replaced.is_ok(), "{what}: {replaced:?}");
            let sealed = group_encrypt(&mut sender, &peer(), group, b"hi", &mut rng).await.unwrap();
            let opened = group_decrypt(sealed.serialized(), &mut keys, &peer()).await;
            assert_eq!(opened.unwrap(), b"hi", "{what}");
            store.flush_sessions().unwrap();
        }
    });
}
