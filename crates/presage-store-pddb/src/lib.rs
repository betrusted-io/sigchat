use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use presage::libsignal_service::protocol::SessionRecord;
use presage::model::identity::OnNewIdentity;

#[cfg(test)]
mod absent_test;
mod backend_mock;
mod backend_none;
mod backend_pddb;
mod before_message;
mod buffering_backend;
mod content;
mod error;
#[cfg(test)]
mod new_session_test;
mod protocol;
#[cfg(feature = "pddb-backend")]
mod put_truncate_smoke;
mod redact;
mod skip_unchanged;
mod state;
mod store;
#[cfg(test)]
mod store_fails_test;
#[cfg(test)]
mod version_1_test;
#[cfg(any(feature = "pddb-backend", test))]
mod write_record;

pub use backend_mock::MockBackend;
pub use backend_none::NoBackend;
#[cfg(feature = "pddb-backend")]
pub use backend_pddb::PddbBackend;
pub use buffering_backend::{BatchGuard, BufferingBackend};
pub use error::Error;
pub use protocol::{IdentityType, PddbProtocolStore, is_backend_error};
#[cfg(feature = "pddb-backend")]
pub use put_truncate_smoke::{SmokeResult, smoke_put_truncates};
pub use redact::{log_id, log_private, log_text, redact_id, redact_text};
pub use skip_unchanged::SkipUnchanged;
pub use xous_pddb_ipc::SYSTEM_BASIS;

type DeviceRecords = Vec<(u32, Vec<u8>)>;

pub trait KvBackend: Send + Sync + fmt::Debug {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, Error>;

    fn get_tail(&self, dict: &str, key: &str, len: usize) -> Result<Option<Vec<u8>>, Error> {
        Ok(self.get(dict, key)?.map(|value| tail(value, len)))
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error>;

    fn delete(&self, dict: &str, key: &str) -> Result<(), Error>;

    fn delete_dict(&self, dict: &str) -> Result<(), Error>;

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, Error>;
}

pub(crate) fn tail(mut value: Vec<u8>, len: usize) -> Vec<u8> {
    value.split_off(value.len().saturating_sub(len))
}

#[derive(Clone)]
pub struct PddbStore {
    pub(crate) backend: Arc<dyn KvBackend>,

    pub(crate) buffering: Option<Arc<BufferingBackend>>,

    pub(crate) session_cache: Arc<Mutex<HashMap<protocol::session_store::SessionKey, SessionRecord>>>,

    pub(crate) session_dirty: Arc<Mutex<HashSet<protocol::session_store::SessionKey>>>,

    pub(crate) kyber_last_resort: Arc<Mutex<HashMap<(IdentityType, u32), bool>>>,

    pub(crate) used_keys: Arc<Mutex<protocol::used_keys::UsedKeys>>,

    pub(crate) new_sender_keys: Arc<Mutex<protocol::sender_key_store::NewSenderKeys>>,

    pub(crate) before_message: Arc<Mutex<Option<before_message::BeforeMessage>>>,

    pub(crate) trust_new_identities: OnNewIdentity,
}

impl PddbStore {
    pub fn new(backend: Arc<dyn KvBackend>) -> Self {
        Self {
            backend,
            buffering: None,
            session_cache: Arc::new(Mutex::new(HashMap::new())),
            session_dirty: Arc::new(Mutex::new(HashSet::new())),
            kyber_last_resort: Arc::new(Mutex::new(HashMap::new())),
            used_keys: Default::default(),
            new_sender_keys: Default::default(),
            before_message: Default::default(),
            trust_new_identities: OnNewIdentity::Trust,
        }
    }

    pub fn new_buffering(inner: Arc<dyn KvBackend>) -> Self {
        let buffering = Arc::new(BufferingBackend::new(inner));
        let backend: Arc<dyn KvBackend> = buffering.clone();
        Self {
            backend,
            buffering: Some(buffering),
            session_cache: Arc::new(Mutex::new(HashMap::new())),
            session_dirty: Arc::new(Mutex::new(HashSet::new())),
            kyber_last_resort: Arc::new(Mutex::new(HashMap::new())),
            used_keys: Default::default(),
            new_sender_keys: Default::default(),
            before_message: Default::default(),
            trust_new_identities: OnNewIdentity::Trust,
        }
    }

    pub fn with_mock_backend() -> Self { Self::new(Arc::new(MockBackend::new())) }

    pub fn begin_send_batch(&self) -> Result<Option<BatchGuard<'_>>, Error> {
        match self.buffering.as_deref() {
            Some(b) => b.begin_batch().map(Some),
            None => Ok(None),
        }
    }

    pub fn is_send_batching(&self) -> bool {
        self.buffering.as_deref().map(|b| b.is_batching()).unwrap_or(false)
    }

    pub fn has_account_state(&self) -> Result<bool, Error> {
        self.backend.get(state::DICT, state::KEY_REGISTRATION)?;
        let mut dicts = vec![state::DICT.to_string()];
        for identity in [IdentityType::Aci, IdentityType::Pni] {
            dicts.push(protocol::dict_session(identity));
            dicts.push(protocol::dict_identity(identity));
            dicts.push(protocol::dict_prekey_bundle(identity));
            dicts.push(protocol::dict_signed_prekey(identity));
            dicts.push(protocol::dict_kyber_prekey(identity));
            dicts.push(protocol::dict_kyber_meta(identity));
            dicts.push(protocol::dict_sender_key(identity));
        }
        for dict in dicts {
            if !self.backend.list_keys(&dict)?.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn session_cache_len(&self) -> usize { self.session_cache.lock().map(|c| c.len()).unwrap_or(0) }

    pub fn session_dirty_len(&self) -> usize { self.session_dirty.lock().map(|d| d.len()).unwrap_or(0) }

    pub fn flush_sessions(&self) -> Result<usize, Error> {
        let sender_keys = self.write_sender_keys();
        let written = self.write_sessions()?;
        sender_keys?;
        let mut used = self.used_keys.lock().map_err(|_| Error::backend("used keys mutex poisoned"))?;
        used.write(self)?;
        Ok(written)
    }

    fn write_sender_keys(&self) -> Result<(), Error> {
        let mut new =
            self.new_sender_keys.lock().map_err(|_| Error::backend("sender keys mutex poisoned"))?;
        let mut first_err = None;
        new.retain(|(identity, key), record| {
            match self.backend.put(&protocol::dict_sender_key(*identity), key, record) {
                Ok(()) => false,
                Err(e) => {
                    first_err.get_or_insert(e);
                    true
                }
            }
        });
        first_err.map_or(Ok(()), Err)
    }

    fn write_sessions(&self) -> Result<usize, Error> {
        use protocol::session_store::{backend_get_session_bundle, backend_put_session_bundle};

        let mut dirty =
            self.session_dirty.lock().map_err(|_| Error::backend("session dirty mutex poisoned"))?;
        if dirty.is_empty() {
            return Ok(0);
        }
        let cache = self.session_cache.lock().map_err(|_| Error::backend("session cache mutex poisoned"))?;

        let mut groups: HashMap<(protocol::IdentityType, String), DeviceRecords> = HashMap::new();
        for key in dirty.iter() {
            let Some(record) = cache.get(key) else {
                continue;
            };
            let bytes = record.serialize().map_err(|e| Error::Encode(e.to_string()))?;
            groups.entry((key.0, key.1.clone())).or_default().push((key.2, bytes));
        }

        let write = |identity, name: &str, entries: DeviceRecords| -> Result<usize, Error> {
            let dict = protocol::dict_session(identity);
            let written = entries.len();
            let mut bundle = backend_get_session_bundle(&*self.backend, &dict, name)?.unwrap_or_default();
            bundle.extend(entries);
            backend_put_session_bundle(&*self.backend, &dict, name, &bundle)?;
            Ok(written)
        };

        let unwritten =
            self.new_sender_keys.lock().map_err(|_| Error::backend("sender keys mutex poisoned"))?;
        let waits_for_group_key = |identity, name: &str| {
            let of_sender = |key: &str| key.strip_prefix(name).is_some_and(|rest| rest.starts_with('.'));
            unwritten.keys().any(|(i, key)| *i == identity && of_sender(key))
        };

        let mut written = 0_usize;
        let mut failed = HashSet::new();
        let mut first_err = None;
        for ((identity, name), entries) in groups {
            if waits_for_group_key(identity, &name) {
                failed.insert((identity, name));
                continue;
            }
            match write(identity, &name, entries) {
                Ok(n) => written += n,
                Err(e) => {
                    failed.insert((identity, name));
                    first_err.get_or_insert(e);
                }
            }
        }
        dirty.retain(|key| failed.contains(&(key.0, key.1.clone())));
        first_err.map_or(Ok(written), Err)
    }
}

impl fmt::Debug for PddbStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PddbStore")
            .field("session_cache_len", &self.session_cache_len())
            .field("session_dirty_len", &self.session_dirty_len())
            .field("send_batching", &self.is_send_batching())
            .field("trust_new_identities", &self.trust_new_identities)
            .finish_non_exhaustive()
    }
}

pub(crate) fn get_or_absent<T, E>(
    backend: &dyn KvBackend,
    dict: &str,
    key: &str,
    decode: impl FnOnce(&[u8]) -> Result<T, E>,
) -> Result<Option<T>, Error> {
    let bytes = match backend.get(dict, key) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(Error::Unreadable(e)) => {
            tracing::warn!("{dict}/{}: {e}, read as absent", log_id(key));
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let record = decode(&bytes).ok();
    if record.is_none() {
        // The decoder's error stays out of the log: it can quote the record.
        tracing::warn!("{dict}/{}: {} bytes do not decode, read as absent", log_id(key), bytes.len());
    }
    Ok(record)
}

pub(crate) fn backend_get_json<T: for<'de> serde::Deserialize<'de>>(
    backend: &dyn KvBackend,
    dict: &str,
    key: &str,
) -> Result<Option<T>, Error> {
    match backend.get(dict, key)? {
        Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        None => Ok(None),
    }
}

pub(crate) fn backend_put_json<T: serde::Serialize + ?Sized>(
    backend: &dyn KvBackend,
    dict: &str,
    key: &str,
    value: &T,
) -> Result<(), Error> {
    let bytes = serde_json::to_vec(value).map_err(Error::encode)?;
    backend.put(dict, key, &bytes)?;
    Ok(())
}

pub(crate) fn list_keys_as_u32s(backend: &dyn KvBackend, dict: &str) -> Result<Vec<u32>, Error> {
    Ok(backend.list_keys(dict)?.into_iter().filter_map(|k| k.parse::<u32>().ok()).collect())
}

pub(crate) fn backend_get_json_required<T: for<'de> serde::Deserialize<'de>>(
    backend: &dyn KvBackend,
    dict: &str,
    key: &str,
    missing_msg: impl FnOnce() -> String,
) -> Result<T, Error> {
    match backend.get(dict, key)? {
        Some(bytes) => Ok(serde_json::from_slice(&bytes)?),
        None => Err(Error::Backend(missing_msg())),
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use futures_lite::future::block_on;
    use presage::libsignal_service::{
        Profile,
        prelude::{MasterKey, ProfileKey, Uuid},
        profile_name::ProfileName,
        protocol::IdentityKeyPair,
    };
    use presage::manager::RegistrationData;
    use presage::store::{ContentsStore, StateStore};

    use super::*;

    pub(crate) fn fixture_registration() -> RegistrationData {
        let phone_number = serde_json::to_value(phonenumber::parse(None, "+15555550100").unwrap()).unwrap();
        let json_str = format!(
            "{{\"signal_servers\":\"Production\",\
              \"device_name\":\"xous-test\",\
              \"phone_number\":{phone_number},\
              \"uuid\":\"00000000-0000-4000-8000-000000000001\",\
              \"pni\":\"00000000-0000-4000-8000-000000000002\",\
              \"password\":\"test-password\",\
              \"device_id\":2,\
              \"registration_id\":1234,\
              \"pni_registration_id\":5678,\
              \"profile_key\":\"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\"}}"
        );
        serde_json::from_str(&json_str).expect("fixture deserializes")
    }

    fn fixture_profile() -> Profile {
        Profile {
            name: None,
            about: Some("hello from xous".to_string()),
            about_emoji: Some("\u{1F44B}".to_string()),
            avatar: None,
            unrestricted_unidentified_access: false,
        }
    }

    #[test]
    fn empty_store_reports_unregistered() {
        let store = PddbStore::with_mock_backend();
        block_on(async {
            assert!(!store.is_registered().await);
            assert!(store.load_registration_data().await.unwrap().is_none());
            assert!(store.sender_certificate().await.unwrap().is_none());
            assert!(store.fetch_master_key().await.unwrap().is_none());
        });
    }

    #[test]
    fn registration_data_round_trip() {
        let mut store = PddbStore::with_mock_backend();
        let reg = fixture_registration();
        block_on(async {
            store.save_registration_data(&reg).await.unwrap();
            assert!(store.is_registered().await);
            let loaded = store.load_registration_data().await.unwrap().unwrap();
            assert_eq!(serde_json::to_value(&loaded).unwrap(), serde_json::to_value(&reg).unwrap(),);
        });
    }

    #[test]
    fn identity_key_pair_round_trip() {
        let store = PddbStore::with_mock_backend();
        let mut rng = rand::rng();
        let aci_kp = IdentityKeyPair::generate(&mut rng);
        let pni_kp = IdentityKeyPair::generate(&mut rng);

        block_on(async {
            store.set_aci_identity_key_pair(aci_kp).await.unwrap();
            store.set_pni_identity_key_pair(pni_kp).await.unwrap();
            assert!(store.backend.get("signal.state", "aci_identity_key_pair").unwrap().is_some());
            assert!(store.backend.get("signal.state", "pni_identity_key_pair").unwrap().is_some());
        });
    }

    #[test]
    fn master_key_round_trip() {
        let store = PddbStore::with_mock_backend();
        let raw = [0xab_u8; 32];
        let mk = MasterKey::from_slice(&raw).unwrap();
        block_on(async {
            store.store_master_key(Some(&mk)).await.unwrap();
            let loaded = store.fetch_master_key().await.unwrap().unwrap();
            assert_eq!(loaded.inner, raw);

            store.store_master_key(None).await.unwrap();
            assert!(store.fetch_master_key().await.unwrap().is_none());
        });
    }

    #[test]
    fn clear_registration_resets_state() {
        let mut store = PddbStore::with_mock_backend();
        let reg = fixture_registration();
        let mk = MasterKey::from_slice(&[0x77_u8; 32]).unwrap();
        block_on(async {
            store.save_registration_data(&reg).await.unwrap();
            store.store_master_key(Some(&mk)).await.unwrap();
            assert!(store.is_registered().await);

            store.clear_registration().await.unwrap();
            assert!(!store.is_registered().await);
            assert!(store.load_registration_data().await.unwrap().is_none());
            assert!(store.fetch_master_key().await.unwrap().is_none());
        });
    }

    #[test]
    fn empty_store_has_no_account_state() {
        let store = PddbStore::with_mock_backend();
        assert!(!store.has_account_state().unwrap());
    }

    #[test]
    fn registration_counts_as_account_state_until_cleared() {
        let mut store = PddbStore::with_mock_backend();
        block_on(async {
            store.save_registration_data(&fixture_registration()).await.unwrap();
            assert!(store.has_account_state().unwrap());

            store.clear().await.unwrap();
            assert!(!store.has_account_state().unwrap());
        });
    }

    #[test]
    fn protocol_keys_count_as_account_state() {
        let store = PddbStore::with_mock_backend();
        store.backend.put(&protocol::dict_kyber_prekey(IdentityType::Aci), "17", &[0u8; 4]).unwrap();
        assert!(store.has_account_state().unwrap());
    }

    #[test]
    fn profile_round_trip() {
        let mut store = PddbStore::with_mock_backend();
        let uuid = Uuid::from_str("00000000-0000-4000-8000-000000000003").unwrap();
        let key = ProfileKey::generate([1u8; 32]);
        let mut profile = fixture_profile();
        profile.name =
            Some(ProfileName { given_name: "Alice".to_string(), family_name: Some("P".to_string()) });
        block_on(async {
            assert!(store.profile(uuid, key).await.unwrap().is_none());
            store.save_profile(uuid, key, profile.clone()).await.unwrap();
            let loaded = store.profile(uuid, key).await.unwrap().unwrap();
            assert_eq!(serde_json::to_value(&loaded).unwrap(), serde_json::to_value(&profile).unwrap(),);
        });
    }

    #[test]
    fn empty_name_cached_profile_reads_as_a_cache_miss() {
        let mut store = PddbStore::with_mock_backend();
        let uuid = Uuid::from_str("00000000-0000-4000-8000-000000000004").unwrap();
        let key = ProfileKey::generate([2u8; 32]);
        block_on(async {
            store.save_profile(uuid, key, fixture_profile()).await.unwrap();
            assert!(
                store.profile(uuid, key).await.unwrap().is_none(),
                "a nameless cached profile must read as a miss"
            );

            let mut blank = fixture_profile();
            blank.name = Some(ProfileName { given_name: "   ".to_string(), family_name: None });
            store.save_profile(uuid, key, blank).await.unwrap();
            assert!(store.profile(uuid, key).await.unwrap().is_none());

            assert_eq!(store.backend.list_keys("signal.profiles").unwrap().len(), 1);
        });
    }

    #[test]
    fn named_cached_profile_reads_as_a_cache_hit() {
        let mut store = PddbStore::with_mock_backend();
        let uuid = Uuid::from_str("00000000-0000-4000-8000-000000000005").unwrap();
        let key = ProfileKey::generate([3u8; 32]);
        block_on(async {
            let mut named = fixture_profile();
            named.name = Some(ProfileName { given_name: "Alice".to_string(), family_name: None });
            store.save_profile(uuid, key, named).await.unwrap();
            let loaded = store.profile(uuid, key).await.unwrap().expect("named profile is a hit");
            assert_eq!(loaded.name.as_ref().unwrap().given_name, "Alice");

            let mut fam = fixture_profile();
            fam.name =
                Some(ProfileName { given_name: String::new(), family_name: Some("Precursor".to_string()) });
            store.save_profile(uuid, key, fam).await.unwrap();
            assert!(store.profile(uuid, key).await.unwrap().is_some());
        });
    }

    #[test]
    fn forget_profile_forces_the_next_read_to_miss() {
        let mut store = PddbStore::with_mock_backend();
        let uuid = Uuid::from_str("00000000-0000-4000-8000-000000000006").unwrap();
        let key = ProfileKey::generate([4u8; 32]);
        block_on(async {
            let mut named = fixture_profile();
            named.name = Some(ProfileName { given_name: "Alice".to_string(), family_name: None });
            store.save_profile(uuid, key, named).await.unwrap();
            assert!(store.profile(uuid, key).await.unwrap().is_some());

            store.forget_profile(uuid, key).unwrap();
            assert!(store.profile(uuid, key).await.unwrap().is_none());
            assert!(store.backend.list_keys("signal.profiles").unwrap().is_empty());

            store.forget_profile(uuid, key).unwrap();

            let mut clone = store.clone();
            let mut named2 = fixture_profile();
            named2.name = Some(ProfileName { given_name: "Bob".to_string(), family_name: None });
            clone.save_profile(uuid, key, named2).await.unwrap();
            store.forget_profile(uuid, key).unwrap();
            assert!(clone.profile(uuid, key).await.unwrap().is_none());
        });
    }

    #[test]
    fn clones_share_backend() {
        let store_a = PddbStore::with_mock_backend();
        let mut store_b = store_a.clone();
        block_on(async {
            store_b.save_registration_data(&fixture_registration()).await.unwrap();
            assert!(store_a.is_registered().await);
        });
    }

    use presage::libsignal_service::pre_keys::{KyberPreKeyStoreExt, PreKeysStore};
    use presage::libsignal_service::prelude::SessionStoreExt;
    use presage::libsignal_service::protocol::ServiceId;
    use presage::libsignal_service::protocol::{
        Aci, GenericSignedPreKey, IdentityKeyStore, KeyPair, KyberPreKeyId, KyberPreKeyRecord,
        KyberPreKeyStore, PreKeyId, PreKeyRecord, PreKeyStore, ProtocolAddress, SenderKeyRecord,
        SenderKeyStore, SessionRecord, SessionStore, SignedPreKeyId, SignedPreKeyRecord, SignedPreKeyStore,
        Timestamp, kem,
    };
    use presage::store::Store;

    fn registered_store() -> PddbStore {
        let mut store = PddbStore::with_mock_backend();
        block_on(async {
            store.save_registration_data(&fixture_registration()).await.unwrap();
        });
        store
    }

    fn fixture_address(uuid_str: &str, device: u32) -> ProtocolAddress {
        let aci_uuid = Uuid::from_str(uuid_str).unwrap();
        let aci = Aci::from_uuid_bytes(aci_uuid.into_bytes());
        ProtocolAddress::new(aci.service_id_string(), device.try_into().unwrap())
    }

    #[test]
    fn identity_key_store_round_trip() {
        let store = registered_store();
        let mut rng = rand::rng();
        let aci_kp = IdentityKeyPair::generate(&mut rng);

        block_on(async {
            store.set_aci_identity_key_pair(aci_kp).await.unwrap();
            let mut aci = store.aci_protocol_store();

            let loaded = aci.get_identity_key_pair().await.unwrap();
            assert_eq!(loaded.serialize(), aci_kp.serialize());

            assert_eq!(aci.get_local_registration_id().await.unwrap(), 1234);

            let addr = fixture_address("00000000-0000-4000-8000-000000000010", 1);
            let other_kp = IdentityKeyPair::generate(&mut rng);
            let other_id = *other_kp.identity_key();
            let change = aci.save_identity(&addr, &other_id).await.unwrap();
            assert!(matches!(change, presage::libsignal_service::protocol::IdentityChange::NewOrUnchanged));
            let loaded = aci.get_identity(&addr).await.unwrap().unwrap();
            assert_eq!(loaded, other_id);

            let change = aci.save_identity(&addr, &other_id).await.unwrap();
            assert!(matches!(change, presage::libsignal_service::protocol::IdentityChange::NewOrUnchanged));

            let third_kp = IdentityKeyPair::generate(&mut rng);
            let third_id = *third_kp.identity_key();
            let change = aci.save_identity(&addr, &third_id).await.unwrap();
            assert!(matches!(change, presage::libsignal_service::protocol::IdentityChange::ReplacedExisting));
        });
    }

    #[test]
    fn pre_key_store_round_trip_packed() {
        let store = PddbStore::with_mock_backend();
        let mut rng = rand::rng();
        block_on(async {
            let mut aci = store.aci_protocol_store();
            for id_u32 in [1u32, 2, 3, 100] {
                let kp = KeyPair::generate(&mut rng);
                let record = PreKeyRecord::new(PreKeyId::from(id_u32), &kp);
                aci.save_pre_key(PreKeyId::from(id_u32), &record).await.unwrap();
            }
            for id_u32 in [1u32, 2, 3, 100] {
                let loaded = aci.get_pre_key(PreKeyId::from(id_u32)).await.unwrap();
                assert_eq!(u32::from(loaded.id().unwrap()), id_u32);
            }
            aci.remove_pre_key(PreKeyId::from(2)).await.unwrap();
            assert!(aci.get_pre_key(PreKeyId::from(2)).await.is_err());
            assert!(aci.get_pre_key(PreKeyId::from(3)).await.is_ok());
        });
    }

    #[test]
    fn signed_pre_key_round_trip() {
        let store = PddbStore::with_mock_backend();
        let mut rng = rand::rng();
        let identity_kp = IdentityKeyPair::generate(&mut rng);
        block_on(async {
            let mut aci = store.aci_protocol_store();
            let kp = KeyPair::generate(&mut rng);
            let sig =
                identity_kp.private_key().calculate_signature(&kp.public_key.serialize(), &mut rng).unwrap();
            let id = SignedPreKeyId::from(7);
            let record = SignedPreKeyRecord::new(id, Timestamp::from_epoch_millis(1), &kp, &sig);
            aci.save_signed_pre_key(id, &record).await.unwrap();
            let loaded = aci.get_signed_pre_key(id).await.unwrap();
            assert_eq!(loaded.signature().unwrap(), sig.to_vec());
        });
    }

    #[test]
    fn kyber_pre_key_one_time_round_trip_and_use() {
        let store = PddbStore::with_mock_backend();
        let mut rng = rand::rng();
        let identity_kp = IdentityKeyPair::generate(&mut rng);
        block_on(async {
            let mut aci = store.aci_protocol_store();
            let id = KyberPreKeyId::from(11);
            let record =
                KyberPreKeyRecord::generate(kem::KeyType::Kyber1024, id, identity_kp.private_key()).unwrap();
            aci.save_kyber_pre_key(id, &record).await.unwrap();
            assert!(aci.get_kyber_pre_key(id).await.is_ok());

            let ec_id = SignedPreKeyId::from(13);
            let base = KeyPair::generate(&mut rng).public_key;
            aci.mark_kyber_pre_key_used(id, ec_id, &base).await.unwrap();
            assert!(aci.get_kyber_pre_key(id).await.is_err());
        });
    }

    #[test]
    fn kyber_pre_key_last_resort_dedup() {
        let store = PddbStore::with_mock_backend();
        let mut rng = rand::rng();
        let identity_kp = IdentityKeyPair::generate(&mut rng);
        block_on(async {
            let mut aci = store.aci_protocol_store();
            let id = KyberPreKeyId::from(31);
            let record =
                KyberPreKeyRecord::generate(kem::KeyType::Kyber1024, id, identity_kp.private_key()).unwrap();
            aci.store_last_resort_kyber_pre_key(id, &record).await.unwrap();

            let ec_id = SignedPreKeyId::from(13);
            let base = KeyPair::generate(&mut rng).public_key;

            aci.mark_kyber_pre_key_used(id, ec_id, &base).await.unwrap();
            assert!(aci.get_kyber_pre_key(id).await.is_ok());
            assert!(aci.mark_kyber_pre_key_used(id, ec_id, &base).await.is_err());

            let lasts = aci.load_last_resort_kyber_pre_keys().await.unwrap();
            assert_eq!(lasts.len(), 1);
        });
    }

    #[test]
    fn session_cache_then_flush_then_load() {
        let store = PddbStore::with_mock_backend();
        block_on(async {
            let mut aci = store.aci_protocol_store();
            let addr = fixture_address("00000000-0000-4000-8000-000000000020", 2);
            let session = SessionRecord::new_fresh();
            aci.store_session(&addr, &session).await.unwrap();

            assert_eq!(store.session_cache_len(), 1);
            assert_eq!(store.session_dirty_len(), 1);

            let loaded = aci.load_session(&addr).await.unwrap().unwrap();
            assert_eq!(loaded.serialize().unwrap(), session.serialize().unwrap());

            let written = store.flush_sessions().unwrap();
            assert_eq!(written, 1);
            assert_eq!(store.session_dirty_len(), 0);

            store.session_cache.lock().unwrap().clear();
            let loaded = aci.load_session(&addr).await.unwrap().unwrap();
            assert_eq!(loaded.serialize().unwrap(), session.serialize().unwrap());

            let written = store.flush_sessions().unwrap();
            assert_eq!(written, 0);
        });
    }

    #[test]
    fn sender_key_round_trip() {
        let store = PddbStore::with_mock_backend();
        let mut rng = rand::rng();
        let identity_kp = IdentityKeyPair::generate(&mut rng);
        block_on(async {
            let mut aci = store.aci_protocol_store();
            let addr = fixture_address("00000000-0000-4000-8000-000000000030", 3);
            let dist_id = Uuid::from_str("11111111-2222-3333-4444-555555555555").unwrap();

            use presage::libsignal_service::protocol::create_sender_key_distribution_message;
            let _ = identity_kp;
            let _ = create_sender_key_distribution_message(&addr, dist_id, &mut aci, &mut rng).await.unwrap();

            let loaded = aci.load_sender_key(&addr, dist_id).await.unwrap();
            assert!(loaded.is_some());

            let bytes = loaded.unwrap().serialize().unwrap();
            let cloned = SenderKeyRecord::deserialize(&bytes).unwrap();
            aci.store_sender_key(&addr, dist_id, &cloned).await.unwrap();
            assert!(aci.load_sender_key(&addr, dist_id).await.unwrap().is_some());
        });
    }

    #[test]
    fn next_pre_key_id_increments() {
        let store = PddbStore::with_mock_backend();
        let mut rng = rand::rng();
        block_on(async {
            let mut aci = store.aci_protocol_store();
            assert_eq!(aci.next_pre_key_id().await.unwrap(), 1);
            assert_eq!(aci.next_signed_pre_key_id().await.unwrap(), 1);
            assert_eq!(aci.next_pq_pre_key_id().await.unwrap(), 1);

            let kp = KeyPair::generate(&mut rng);
            aci.save_pre_key(PreKeyId::from(5), &PreKeyRecord::new(PreKeyId::from(5), &kp)).await.unwrap();
            assert_eq!(aci.next_pre_key_id().await.unwrap(), 6);
        });
    }

    #[test]
    fn session_store_ext_delete_paths() {
        let store = PddbStore::with_mock_backend();
        block_on(async {
            let mut aci = store.aci_protocol_store();
            let aci_const = store.aci_protocol_store();
            let aci_uuid = "00000000-0000-4000-8000-000000000040";
            let addr1 = fixture_address(aci_uuid, 1);
            let addr2 = fixture_address(aci_uuid, 2);
            aci.store_session(&addr1, &SessionRecord::new_fresh()).await.unwrap();
            aci.store_session(&addr2, &SessionRecord::new_fresh()).await.unwrap();
            store.flush_sessions().unwrap();

            let aci_id = ServiceId::Aci(presage::libsignal_service::protocol::Aci::from_uuid_bytes(
                Uuid::from_str(aci_uuid).unwrap().into_bytes(),
            ));
            let subs = aci_const.get_sub_device_sessions(&aci_id).await.unwrap();
            assert_eq!(subs.len(), 1);
            assert_eq!(u32::from(subs[0]), 2);

            aci_const.delete_session(&addr1).await.unwrap();
            assert!(aci_const.load_session(&addr1).await.unwrap().is_none());
            assert!(aci_const.load_session(&addr2).await.unwrap().is_some());

            let n = aci_const.delete_all_sessions(&aci_id).await.unwrap();
            assert_eq!(n, 1);
            assert!(aci_const.load_session(&addr2).await.unwrap().is_none());
        });
    }

    #[test]
    fn contact_round_trip() {
        let mut store = PddbStore::with_mock_backend();
        let uuid = Uuid::from_str("00000000-0000-4000-8000-000000000050").unwrap();
        block_on(async {
            let contact = presage::model::contacts::Contact {
                uuid,
                phone_number: None,
                name: "Test User".to_string(),
                verified: Default::default(),
                profile_key: vec![],
                expire_timer: 0,
                expire_timer_version: 2,
                inbox_position: 0,
                avatar: None,
            };
            store.save_contact(&contact).await.unwrap();

            let aci =
                ServiceId::Aci(presage::libsignal_service::protocol::Aci::from_uuid_bytes(uuid.into_bytes()));
            let loaded = store.contact_by_id(&aci).await.unwrap().unwrap();
            assert_eq!(loaded.name, "Test User");

            let all: Vec<_> = store.contacts().await.unwrap().collect();
            assert_eq!(all.len(), 1);
            store.clear_contacts().await.unwrap();
            assert!(store.contact_by_id(&aci).await.unwrap().is_none());
        });
    }

    #[test]
    fn a_message_does_not_replace_a_named_contact_from_the_phone() {
        let mut store = PddbStore::with_mock_backend();
        let uuid = Uuid::from_str("00000000-0000-4000-8000-000000000050").unwrap();
        let aci = ServiceId::Aci(uuid.into());
        let contact = |name: &str, profile_key: Vec<u8>| presage::model::contacts::Contact {
            uuid,
            phone_number: None,
            name: name.to_string(),
            verified: Default::default(),
            profile_key,
            expire_timer: 0,
            expire_timer_version: 2,
            inbox_position: 0,
            avatar: None,
        };
        block_on(async {
            for (stored, saved, kept) in [
                (contact("Phone", vec![]), contact("Profile", vec![1; 32]), "Phone"),
                (contact("", vec![]), contact("Profile", vec![1; 32]), "Profile"),
                (contact("Old", vec![1; 32]), contact("New", vec![2; 32]), "New"),
                (contact("Profile", vec![1; 32]), contact("Phone", vec![]), "Phone"),
                (contact("Old", vec![]), contact("New", vec![]), "New"),
            ] {
                store.clear_contacts().await.unwrap();
                store.save_contact(&stored).await.unwrap();
                store.save_contact(&saved).await.unwrap();
                assert_eq!(store.contact_by_id(&aci).await.unwrap().unwrap().name, kept);
            }
        });
    }

    #[test]
    fn group_round_trip() {
        let store = PddbStore::with_mock_backend();
        let mut store_mut = store.clone();
        let master_key = [42u8; 32];
        block_on(async {
            let group = presage::model::groups::Group {
                title: "Test Group".to_string(),
                avatar: String::new(),
                disappearing_messages_timer: None,
                access_control: None,
                revision: 1,
                members: vec![],
                pending_members: vec![],
                requesting_members: vec![],
                invite_link_password: vec![],
                description: None,
            };
            store.save_group(master_key, group).await.unwrap();

            let loaded = store.group(master_key).await.unwrap().unwrap();
            assert_eq!(loaded.title, "Test Group");

            let all: Vec<_> = store.groups().await.unwrap().collect();
            assert_eq!(all.len(), 1);

            store_mut.clear_groups().await.unwrap();
            assert!(store.group(master_key).await.unwrap().is_none());
        });
    }

    #[test]
    fn profile_key_round_trip() {
        let mut store = PddbStore::with_mock_backend();
        let uuid = Uuid::from_str("00000000-0000-4000-8000-000000000060").unwrap();
        let pk = ProfileKey::generate([2u8; 32]);
        block_on(async {
            assert!(store.upsert_profile_key(&uuid, pk).await.unwrap());
            assert!(!store.upsert_profile_key(&uuid, pk).await.unwrap());

            let aci =
                ServiceId::Aci(presage::libsignal_service::protocol::Aci::from_uuid_bytes(uuid.into_bytes()));
            let loaded = store.profile_key(&aci).await.unwrap().unwrap();
            assert_eq!(loaded.get_bytes(), pk.get_bytes());
        });
    }

    #[test]
    fn a_sticker_pack_is_not_stored_and_an_old_one_can_still_be_removed() {
        let mut store = PddbStore::with_mock_backend();
        let pack = presage::store::StickerPack {
            id: vec![1, 2, 3, 4],
            key: vec![5, 6, 7, 8],
            manifest: presage::store::StickerPackManifest {
                title: "Test".to_string(),
                author: "T".to_string(),
                cover: None,
                stickers: vec![],
            },
        };
        block_on(async {
            store.add_sticker_pack(&pack).await.unwrap();
            assert!(store.sticker_pack(&pack.id).await.unwrap().is_none());
            assert!(!store.remove_sticker_pack(&pack.id).await.unwrap());

            backend_put_json(&*store.backend, "signal.sticker_packs", "01020304", &pack).unwrap();
            let loaded = store.sticker_pack(&[1, 2, 3, 4]).await.unwrap().unwrap();
            assert_eq!(loaded.manifest.title, "Test");

            let all: Vec<_> = store.sticker_packs().await.unwrap().collect();
            assert_eq!(all.len(), 1);

            assert!(store.remove_sticker_pack(&[1, 2, 3, 4]).await.unwrap());
            assert!(!store.remove_sticker_pack(&[1, 2, 3, 4]).await.unwrap());
        });
    }

    #[test]
    fn a_message_is_not_stored_and_old_ones_can_still_be_read() {
        use presage::libsignal_service::content::{Content, ContentBody, Metadata};
        use presage::libsignal_service::proto;
        use presage::libsignal_service::protocol::DeviceId;
        use presage::store::Thread;

        let mut store = PddbStore::with_mock_backend();
        let aci_uuid = Uuid::from_str("00000000-0000-4000-8000-000000000080").unwrap();
        let aci = Aci::from_uuid_bytes(aci_uuid.into_bytes());
        let thread = Thread::Contact(ServiceId::Aci(aci));

        fn build_content(sender: ServiceId, ts: u64) -> Content {
            let body = ContentBody::DataMessage(proto::DataMessage {
                body: Some(format!("hello-{ts}")),
                ..Default::default()
            });
            Content {
                metadata: Metadata {
                    sender,
                    destination: sender,
                    sender_device: DeviceId::try_from(1u32).unwrap(),
                    server_guid: None,
                    timestamp: ts,
                    needs_receipt: false,
                    unidentified_sender: false,
                    was_plaintext: false,
                },
                body,
            }
        }

        block_on(async {
            store.save_message(&thread, build_content(ServiceId::Aci(aci), 100)).await.unwrap();
            assert!(store.message(&thread, 100).await.unwrap().is_none());
            assert_eq!(store.messages(&thread, ..).await.unwrap().count(), 0);
            assert!(!store.delete_message(&thread, 100).await.unwrap());

            for ts in [100u64, 200, 300] {
                let message = build_content(ServiceId::Aci(aci), ts);
                content::store_like_an_earlier_build(&store, &thread, message);
            }

            let msg = store.message(&thread, 200).await.unwrap().unwrap();
            assert_eq!(msg.metadata.timestamp, 200);

            let msgs: Vec<_> = store.messages(&thread, 150u64..=250).await.unwrap().collect();
            assert_eq!(msgs.len(), 1);
            assert_eq!(msgs.into_iter().next().unwrap().unwrap().metadata.timestamp, 200);

            let msgs: Vec<_> = store.messages(&thread, ..).await.unwrap().collect();
            assert_eq!(msgs.len(), 3);
            let timestamps: Vec<u64> = msgs.into_iter().map(|r| r.unwrap().metadata.timestamp).collect();
            assert_eq!(timestamps, vec![100, 200, 300]);

            assert!(store.delete_message(&thread, 200).await.unwrap());
            assert!(!store.delete_message(&thread, 200).await.unwrap());
            assert!(store.message(&thread, 200).await.unwrap().is_none());

            store.clear_thread(&thread).await.unwrap();
            assert!(store.message(&thread, 100).await.unwrap().is_none());
        });
    }

    #[test]
    fn store_clear_resets_everything() {
        use presage::libsignal_service::protocol::create_sender_key_distribution_message;
        let mut store = PddbStore::with_mock_backend();
        let uuid = Uuid::from_str("00000000-0000-4000-8000-000000000070").unwrap();
        let pk = ProfileKey::generate([3u8; 32]);
        block_on(async {
            store.save_registration_data(&fixture_registration()).await.unwrap();
            store.upsert_profile_key(&uuid, pk).await.unwrap();
            let mut aci = store.aci_protocol_store();
            let addr = fixture_address("00000000-0000-4000-8000-000000000071", 1);
            aci.store_session(&addr, &SessionRecord::new_fresh()).await.unwrap();
            store.flush_sessions().unwrap();
            let group = Uuid::from_u128(7);
            create_sender_key_distribution_message(&addr, group, &mut aci, &mut rand::rng()).await.unwrap();

            assert!(store.is_registered().await);
            assert_eq!(store.session_cache_len(), 1);

            store.clear().await.unwrap();
            assert!(!store.is_registered().await);
            let mut aci2 = store.aci_protocol_store();
            assert!(aci2.load_session(&addr).await.unwrap().is_none());
            assert!(aci2.load_sender_key(&addr, group).await.unwrap().is_none());
            assert!(
                store
                    .profile_key(&ServiceId::Aci(presage::libsignal_service::protocol::Aci::from_uuid_bytes(
                        uuid.into_bytes()
                    )))
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(store.session_cache_len(), 0);
        });
    }

    #[test]
    fn buffering_store_passthrough_when_no_batch() {
        use presage::libsignal_service::protocol::IdentityKeyPair;
        let store = PddbStore::new_buffering(Arc::new(MockBackend::new()));
        let mut rng = rand::rng();
        let aci_kp = IdentityKeyPair::generate(&mut rng);
        block_on(async {
            store.set_aci_identity_key_pair(aci_kp).await.unwrap();
            assert!(store.backend.get("signal.state", "aci_identity_key_pair").unwrap().is_some());
        });
    }

    #[test]
    fn buffering_store_writes_buffered_during_batch() {
        use presage::libsignal_service::protocol::IdentityKeyPair;
        let store = PddbStore::new_buffering(Arc::new(MockBackend::new()));
        let mut rng = rand::rng();
        let aci_kp = IdentityKeyPair::generate(&mut rng);

        block_on(async {
            store.backend.put("signal.state", "sentinel", b"baseline").unwrap();

            let guard = store.begin_send_batch().unwrap().expect("buffering");
            assert!(store.is_send_batching());

            store.set_aci_identity_key_pair(aci_kp).await.unwrap();
            assert!(guard.buffered_len() >= 1);

            drop(guard);
            assert!(!store.is_send_batching());

            assert!(store.backend.get("signal.state", "aci_identity_key_pair").unwrap().is_none());
            assert_eq!(
                store.backend.get("signal.state", "sentinel").unwrap().as_deref(),
                Some(b"baseline".as_slice())
            );
        });
    }

    #[test]
    fn buffering_store_commit_persists_writes() {
        use presage::libsignal_service::protocol::IdentityKeyPair;
        let store = PddbStore::new_buffering(Arc::new(MockBackend::new()));
        let mut rng = rand::rng();
        let aci_kp = IdentityKeyPair::generate(&mut rng);

        block_on(async {
            let guard = store.begin_send_batch().unwrap().expect("buffering");
            store.set_aci_identity_key_pair(aci_kp).await.unwrap();
            let n = guard.commit().unwrap();
            assert!(n >= 1);
            assert!(!store.is_send_batching());

            assert!(store.backend.get("signal.state", "aci_identity_key_pair").unwrap().is_some());
        });
    }

    #[test]
    fn buffering_store_read_through_during_batch() {
        use presage::libsignal_service::protocol::{
            Aci, IdentityKey, IdentityKeyPair, IdentityKeyStore, ProtocolAddress,
        };
        let mut store = PddbStore::new_buffering(Arc::new(MockBackend::new()));
        let mut rng = rand::rng();
        let local_kp = IdentityKeyPair::generate(&mut rng);
        let peer_kp = IdentityKeyPair::generate(&mut rng);

        block_on(async {
            store.set_aci_identity_key_pair(local_kp).await.unwrap();
            store.save_registration_data(&fixture_registration()).await.unwrap();

            let peer_addr = ProtocolAddress::new(
                Aci::from_uuid_bytes(
                    Uuid::from_str("00000000-0000-4000-8000-0000000000ab").unwrap().into_bytes(),
                )
                .service_id_string(),
                1u32.try_into().unwrap(),
            );

            let guard = store.begin_send_batch().unwrap().expect("buffering");
            let mut aci = store.aci_protocol_store();
            let peer_id: IdentityKey = *peer_kp.identity_key();
            aci.save_identity(&peer_addr, &peer_id).await.unwrap();
            let read_back = aci.get_identity(&peer_addr).await.unwrap();
            assert_eq!(read_back.as_ref(), Some(&peer_id));
            guard.commit().unwrap();

            let aci2 = store.aci_protocol_store();
            let read_back = aci2.get_identity(&peer_addr).await.unwrap();
            assert_eq!(read_back.as_ref(), Some(&peer_id));
        });
    }

    #[test]
    fn buffering_store_rejects_nested_batches() {
        let store = PddbStore::new_buffering(Arc::new(MockBackend::new()));
        let _guard = store.begin_send_batch().unwrap().expect("buffering");
        assert!(store.begin_send_batch().is_err());
    }

    #[test]
    fn non_buffering_store_returns_none() {
        let store = PddbStore::with_mock_backend();
        assert!(matches!(store.begin_send_batch(), Ok(None)));
        assert!(!store.is_send_batching());
    }
}
