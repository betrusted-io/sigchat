use async_trait::async_trait;
use presage::libsignal_service::protocol::{
    CiphertextMessageType, GenericSignedPreKey, KyberPreKeyId, KyberPreKeyRecord, KyberPreKeyStore,
    PublicKey, SignalProtocolError, SignedPreKeyId,
};
use serde::{Deserialize, Serialize};

use super::{
    PddbProtocolStore, backend_get_json_protocol, backend_put_json_protocol, dict_kyber_meta,
    dict_kyber_prekey, protocol_backend_err,
};
use crate::{Error, list_keys_as_u32s};

#[derive(Serialize, Deserialize)]
pub(super) struct KyberStored {
    pub(super) record: Vec<u8>,
    pub(super) is_last_resort: bool,
}

const ONE_TIME_END: &[u8] = br#"],"is_last_resort":false}"#;

pub(super) fn store_envelope(
    proto: &PddbProtocolStore,
    id: KyberPreKeyId,
    record: &KyberPreKeyRecord,
    is_last_resort: bool,
) -> Result<(), SignalProtocolError> {
    let dict = dict_kyber_prekey(proto.identity);
    let key = u32::from(id).to_string();
    let envelope = KyberStored { record: record.serialize()?, is_last_resort };
    if let Ok(mut known) = proto.store.kyber_last_resort.lock() {
        known.remove(&(proto.identity, id.into()));
    }
    backend_put_json_protocol(&*proto.store.backend, &dict, &key, &envelope, "encode kyber envelope")?;
    proto.used_keys()?.kyber.remove(&(proto.identity, id.into()));
    remember_last_resort(proto, id.into(), is_last_resort);
    Ok(())
}

fn remember_last_resort(proto: &PddbProtocolStore, id: u32, is_last_resort: bool) {
    if let Ok(mut known) = proto.store.kyber_last_resort.lock() {
        known.insert((proto.identity, id), is_last_resort);
    }
}

pub(super) fn last_resort_ids(proto: &PddbProtocolStore) -> Result<Vec<u32>, SignalProtocolError> {
    let dict = dict_kyber_prekey(proto.identity);
    let mut found = Vec::new();
    for id in list_keys_as_u32s(&*proto.store.backend, &dict).map_err(protocol_backend_err)? {
        let known =
            proto.store.kyber_last_resort.lock().ok().and_then(|k| k.get(&(proto.identity, id)).copied());
        let is_last_resort = match known {
            Some(is_last_resort) => is_last_resort,
            None => {
                let is_last_resort = if is_one_time_by_its_end(proto, &dict, id)? {
                    false
                } else {
                    let Some(envelope) = load_envelope(proto, id.into())? else { continue };
                    envelope.is_last_resort
                };
                remember_last_resort(proto, id, is_last_resort);
                is_last_resort
            }
        };
        if is_last_resort {
            found.push(id);
        }
    }
    Ok(found)
}

fn is_one_time_by_its_end(
    proto: &PddbProtocolStore,
    dict: &str,
    id: u32,
) -> Result<bool, SignalProtocolError> {
    match proto.store.backend.get_tail(dict, &id.to_string(), ONE_TIME_END.len()) {
        Ok(end) => Ok(end.as_deref() == Some(ONE_TIME_END)),
        Err(Error::Unreadable(_)) => Ok(false),
        Err(e) => Err(protocol_backend_err(e)),
    }
}

pub(super) fn load_envelope(
    proto: &PddbProtocolStore,
    id: KyberPreKeyId,
) -> Result<Option<KyberStored>, SignalProtocolError> {
    if proto.used_keys()?.kyber.contains(&(proto.identity, id.into())) {
        return Ok(None);
    }
    let dict = dict_kyber_prekey(proto.identity);
    let key = u32::from(id).to_string();
    backend_get_json_protocol(&*proto.store.backend, &dict, &key)
}

#[async_trait(?Send)]
impl KyberPreKeyStore for PddbProtocolStore {
    async fn get_kyber_pre_key(
        &self,
        kyber_prekey_id: KyberPreKeyId,
    ) -> Result<KyberPreKeyRecord, SignalProtocolError> {
        let envelope =
            load_envelope(self, kyber_prekey_id)?.ok_or(SignalProtocolError::InvalidKyberPreKeyId)?;
        KyberPreKeyRecord::deserialize(&envelope.record)
    }

    async fn save_kyber_pre_key(
        &mut self,
        kyber_prekey_id: KyberPreKeyId,
        record: &KyberPreKeyRecord,
    ) -> Result<(), SignalProtocolError> {
        store_envelope(self, kyber_prekey_id, record, false)
    }

    async fn mark_kyber_pre_key_used(
        &mut self,
        kyber_prekey_id: KyberPreKeyId,
        ec_prekey_id: SignedPreKeyId,
        base_key: &PublicKey,
    ) -> Result<(), SignalProtocolError> {
        let envelope =
            load_envelope(self, kyber_prekey_id)?.ok_or(SignalProtocolError::InvalidKyberPreKeyId)?;

        let mut used = self.used_keys()?;
        if envelope.is_last_resort {
            let dict = dict_kyber_meta(self.identity);
            let key = format!("{}.{}", u32::from(kyber_prekey_id), u32::from(ec_prekey_id));
            let new_base_bytes = base_key.serialize();

            let stored = self.store.backend.get(&dict, &key).map_err(protocol_backend_err)?;
            let held = used.base_keys.get(&(self.identity, key.clone())).map(|base_key| base_key.as_ref());
            if held.or(stored.as_deref()) == Some(new_base_bytes.as_ref()) {
                return Err(SignalProtocolError::InvalidMessage(
                    CiphertextMessageType::PreKey,
                    "reused base key",
                ));
            }
            used.base_keys.insert((self.identity, key), new_base_bytes);
        } else {
            used.kyber.insert((self.identity, kyber_prekey_id.into()));
        }

        Ok(())
    }
}

pub(super) fn count_kyber_pre_keys(
    store: &PddbProtocolStore,
    last_resort_only: bool,
) -> Result<usize, SignalProtocolError> {
    if last_resort_only {
        return Ok(last_resort_ids(store)?.len());
    }
    let dict = dict_kyber_prekey(store.identity);
    let ids = list_keys_as_u32s(&*store.store.backend, &dict).map_err(protocol_backend_err)?;
    Ok(ids.len())
}

pub(super) fn max_kyber_pre_key_id(store: &PddbProtocolStore) -> Result<Option<u32>, SignalProtocolError> {
    let dict = dict_kyber_prekey(store.identity);
    let ids = list_keys_as_u32s(&*store.store.backend, &dict).map_err(protocol_backend_err)?;
    Ok(ids.into_iter().max())
}

pub(super) fn max_last_resort_kyber_pre_key_id(
    store: &PddbProtocolStore,
) -> Result<Option<u32>, SignalProtocolError> {
    Ok(last_resort_ids(store)?.into_iter().max())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use futures_lite::future::block_on;
    use presage::libsignal_service::pre_keys::{KyberPreKeyStoreExt, PreKeysStore};
    use presage::libsignal_service::protocol::{KeyPair, kem};
    use presage::store::Store;

    use super::*;
    use crate::{IdentityType, KvBackend, MockBackend, PddbStore};

    type Fault = (u32, fn() -> Error);

    #[derive(Debug, Default)]
    struct Storage {
        records: MockBackend,
        reads: AtomicUsize,
        tails: AtomicUsize,
        put_is_lost: AtomicBool,
        put_reports_an_error: AtomicBool,
        fault: Mutex<Option<Fault>>,
    }

    impl KvBackend for Storage {
        fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, Error> {
            if dict.ends_with(".kyber_prekey") {
                self.reads.fetch_add(1, Ordering::Relaxed);
            }
            self.check_fault(key)?;
            self.records.get(dict, key)
        }

        fn get_tail(&self, dict: &str, key: &str, len: usize) -> Result<Option<Vec<u8>>, Error> {
            self.tails.fetch_add(1, Ordering::Relaxed);
            self.check_fault(key)?;
            self.records.get_tail(dict, key, len)
        }

        fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> {
            if self.put_is_lost.load(Ordering::Relaxed) {
                return Err(Error::backend("lost"));
            }
            self.records.put(dict, key, value)?;
            if self.put_reports_an_error.load(Ordering::Relaxed) {
                return Err(Error::backend("stored, but not reported so"));
            }
            Ok(())
        }

        fn delete(&self, dict: &str, key: &str) -> Result<(), Error> { self.records.delete(dict, key) }

        fn delete_dict(&self, dict: &str) -> Result<(), Error> { self.records.delete_dict(dict) }

        fn list_keys(&self, dict: &str) -> Result<Vec<String>, Error> { self.records.list_keys(dict) }
    }

    impl Storage {
        fn check_fault(&self, key: &str) -> Result<(), Error> {
            match *self.fault.lock().unwrap() {
                Some((id, error)) if key == id.to_string() => Err(error()),
                _ => Ok(()),
            }
        }

        fn reads_and_tails_of(&self, calls: impl FnOnce()) -> (usize, usize) {
            let counts = || (self.reads.load(Ordering::Relaxed), self.tails.load(Ordering::Relaxed));
            let before = counts();
            calls();
            let after = counts();
            (after.0 - before.0, after.1 - before.1)
        }

        fn put_as_version_1(&self, identity: IdentityType, id: u32, is_last_resort: bool) {
            let record = serde_json::to_string(&new_key(id).serialize().unwrap()).unwrap();
            let json = format!(r#"{{"record":{record},"is_last_resort":{is_last_resort}}}"#);
            self.records.put(&dict_kyber_prekey(identity), &id.to_string(), json.as_bytes()).unwrap();
        }

        fn contents(&self, identity: IdentityType) -> Vec<(String, Vec<u8>)> {
            let dict = dict_kyber_prekey(identity);
            let mut keys = self.records.list_keys(&dict).unwrap();
            keys.sort();
            keys.into_iter().map(|k| (k.clone(), self.records.get(&dict, &k).unwrap().unwrap())).collect()
        }
    }

    fn new_key(id: u32) -> KyberPreKeyRecord {
        let signer = KeyPair::generate(&mut rand::rng());
        KyberPreKeyRecord::generate(kem::KeyType::Kyber1024, id.into(), &signer.private_key).unwrap()
    }

    fn make() -> (Arc<Storage>, PddbStore) {
        let storage = Arc::new(Storage::default());
        (storage.clone(), PddbStore::new_buffering(storage))
    }

    #[derive(Debug, PartialEq)]
    struct Answers {
        all: usize,
        last_resort: usize,
        highest_last_resort: Option<u32>,
        last_resort_records: Vec<Vec<u8>>,
        next: u32,
    }

    fn answers(keys: &PddbProtocolStore) -> Answers {
        block_on(async {
            let records = keys.load_last_resort_kyber_pre_keys().await.unwrap();
            Answers {
                all: keys.kyber_pre_keys_count(false).await.unwrap(),
                last_resort: keys.kyber_pre_keys_count(true).await.unwrap(),
                highest_last_resort: keys.last_resort_kyber_prekey_id().await.unwrap().map(u32::from),
                last_resort_records: records.iter().map(|r| r.serialize().unwrap()).collect(),
                next: keys.next_pq_pre_key_id().await.unwrap(),
            }
        })
    }

    fn answers_of_version_1(keys: &PddbProtocolStore) -> Answers {
        let ids = list_keys_as_u32s(&*keys.store.backend, &dict_kyber_prekey(keys.identity)).unwrap();
        let mut last_resort = 0;
        let mut best: Option<u32> = None;
        let mut last_resort_records = Vec::new();
        for id in &ids {
            if let Some(env) = load_envelope(keys, KyberPreKeyId::from(*id)).unwrap() {
                if env.is_last_resort {
                    last_resort += 1;
                    best = Some(best.map_or(*id, |b| b.max(*id)));
                    last_resort_records.push(env.record);
                }
            }
        }
        Answers {
            all: ids.len(),
            last_resort,
            highest_last_resort: best,
            last_resort_records,
            next: ids.into_iter().max().map(|id| id + 1).unwrap_or(1),
        }
    }

    #[track_caller]
    fn assert_same_twice(keys: &PddbProtocolStore) -> Answers {
        let expected = answers_of_version_1(keys);
        assert_eq!(answers(keys), expected);
        assert_eq!(answers(keys), expected, "asked again");
        expected
    }

    fn check(keys: &PddbProtocolStore) {
        block_on(async {
            let id = keys.last_resort_kyber_prekey_id().await.unwrap().unwrap();
            keys.get_kyber_pre_key(id).await.unwrap();
            assert_eq!(keys.kyber_pre_keys_count(true).await.unwrap(), 1);
            assert_eq!(keys.last_resort_kyber_prekey_id().await.unwrap(), Some(id));
        });
    }

    #[test]
    fn a_check_reads_only_the_last_resort_keys_whole() {
        let (storage, store) = make();
        for (identity, total) in [(IdentityType::Aci, 25), (IdentityType::Pni, 26)] {
            for id in 1..=total {
                storage.put_as_version_1(identity, id, id == total);
            }
        }
        let contents = || [IdentityType::Aci, IdentityType::Pni].map(|identity| storage.contents(identity));
        let before = contents();
        let both = || {
            check(&store.aci_protocol_store());
            check(&store.pni_protocol_store());
        };
        assert_eq!(storage.reads_and_tails_of(both), (4, 51), "the end of each key, two keys whole, twice");
        assert_eq!(storage.reads_and_tails_of(both), (2, 0), "the two last-resort keys");
        assert!(contents() == before, "a check changes nothing in storage");
    }

    #[test]
    fn a_key_is_stored_as_version_1_stored_it() {
        let (storage, store) = make();
        let mut keys = store.aci_protocol_store();
        let key = new_key(1);
        block_on(keys.store_last_resort_kyber_pre_key(1.into(), &key)).unwrap();
        let record = serde_json::to_string(&key.serialize().unwrap()).unwrap();
        let json = format!(r#"{{"record":{record},"is_last_resort":true}}"#);
        assert!(storage.contents(IdentityType::Aci) == [("1".to_string(), json.into_bytes())]);
    }

    #[test]
    fn the_answers_are_those_of_version_1() {
        let stores: [(&[u32], &[u32]); 6] = [
            (&[], &[]),
            (&[1, 2, 3], &[]),
            (&[2, 3], &[1]),
            (&[1, 3], &[2]),
            (&[1, 2], &[3]),
            (&[2, 9, 10], &[1, 11]),
        ];
        for (one_time, last_resort) in stores {
            let (storage, store) = make();
            one_time.iter().for_each(|id| storage.put_as_version_1(IdentityType::Aci, *id, false));
            last_resort.iter().for_each(|id| storage.put_as_version_1(IdentityType::Aci, *id, true));
            storage.records.put(&dict_kyber_prekey(IdentityType::Aci), "not a number", b"x").unwrap();
            let found = assert_same_twice(&store.aci_protocol_store());
            assert_eq!(found.all, one_time.len() + last_resort.len());
            assert_eq!(found.last_resort, last_resort.len());
            assert_eq!(found.highest_last_resort, last_resort.iter().max().copied());
        }
    }

    #[test]
    fn the_answers_follow_a_change() {
        let (storage, mut store) = make();
        (1..=4).for_each(|id| storage.put_as_version_1(IdentityType::Aci, id, id == 4));
        let mut keys = store.aci_protocol_store();
        assert_same_twice(&keys);

        let base_key = KeyPair::generate(&mut rand::rng()).public_key;
        block_on(keys.mark_kyber_pre_key_used(2.into(), 1.into(), &base_key)).unwrap();
        store.flush_sessions().unwrap();
        assert_eq!(assert_same_twice(&keys).all, 3, "a used key");

        block_on(keys.remove_kyber_pre_key(4.into())).unwrap();
        assert_eq!(assert_same_twice(&keys).last_resort, 0, "a removed last-resort key");

        block_on(keys.save_kyber_pre_key(4.into(), &new_key(4))).unwrap();
        block_on(keys.store_last_resort_kyber_pre_key(5.into(), &new_key(5))).unwrap();
        assert_eq!(assert_same_twice(&keys).highest_last_resort, Some(5), "a new batch");

        let writer = store.clone();
        let batch = writer.begin_send_batch().unwrap().unwrap();
        block_on(keys.store_last_resort_kyber_pre_key(6.into(), &new_key(6))).unwrap();
        assert_eq!(assert_same_twice(&keys).highest_last_resort, Some(6), "in a send batch");
        drop(batch);
        assert_eq!(assert_same_twice(&keys).highest_last_resort, Some(5), "after a dropped batch");
        block_on(keys.save_kyber_pre_key(6.into(), &new_key(6))).unwrap();
        assert_eq!(assert_same_twice(&keys).highest_last_resort, Some(5), "its number is used again");

        block_on(store.clear()).unwrap();
        assert_eq!(assert_same_twice(&keys).all, 0, "after a clear");
        (1..=5).for_each(|id| storage.put_as_version_1(IdentityType::Aci, id, id == 1));
        assert_eq!(assert_same_twice(&keys).highest_last_resort, Some(1), "old numbers after a clear");
    }

    #[test]
    fn the_same_number_differs_between_the_identities() {
        let (storage, store) = make();
        storage.put_as_version_1(IdentityType::Aci, 1, true);
        storage.put_as_version_1(IdentityType::Pni, 1, false);
        for _ in 0..2 {
            assert_eq!(assert_same_twice(&store.aci_protocol_store()).last_resort, 1);
            assert_eq!(assert_same_twice(&store.pni_protocol_store()).last_resort, 0);
        }
    }

    #[test]
    fn a_damaged_record_is_absent_each_time() {
        let _alone = crate::absent_test::DAMAGED_READS.lock().unwrap();
        let (storage, store) = make();
        storage.put_as_version_1(IdentityType::Aci, 1, true);
        storage.records.put(&dict_kyber_prekey(IdentityType::Aci), "2", b"{\"record\":[8,").unwrap();
        let keys = store.aci_protocol_store();
        block_on(async {
            for _ in 0..2 {
                assert_eq!(keys.kyber_pre_keys_count(true).await.unwrap(), 1);
                assert_eq!(keys.last_resort_kyber_prekey_id().await.unwrap(), Some(1.into()));
                assert_eq!(keys.load_last_resort_kyber_pre_keys().await.unwrap().len(), 1);
                assert_eq!(keys.kyber_pre_keys_count(false).await.unwrap(), 2);
            }
        });
    }

    #[test]
    fn a_key_on_a_damaged_page_is_absent_and_one_in_a_locked_basis_is_an_error() {
        let _alone = crate::absent_test::DAMAGED_READS.lock().unwrap();
        for damaged in [1, 2] {
            let (storage, store) = make();
            storage.put_as_version_1(IdentityType::Aci, 1, true);
            storage.put_as_version_1(IdentityType::Aci, 2, false);
            let keys = store.aci_protocol_store();
            let fault = |error| *storage.fault.lock().unwrap() = error;

            fault(Some((damaged, || Error::backend("the system basis is locked"))));
            block_on(async {
                assert!(keys.last_resort_kyber_prekey_id().await.is_err(), "key {damaged}");
                assert!(keys.kyber_pre_keys_count(true).await.is_err(), "key {damaged}");
                assert!(keys.load_last_resort_kyber_pre_keys().await.is_err(), "key {damaged}");
            });

            fault(Some((damaged, || Error::Unreadable("damaged page".into()))));
            let found = assert_same_twice(&keys);
            assert_eq!((found.all, found.last_resort, found.next), (2, usize::from(damaged == 2), 3));

            fault(None);
            assert_eq!(assert_same_twice(&keys).last_resort, 1, "key {damaged} can be read again");
        }
    }

    #[test]
    fn a_record_with_another_end_is_read_whole() {
        let (storage, store) = make();
        let dict = dict_kyber_prekey(IdentityType::Aci);
        storage.records.put(&dict, "1", br#"{"record":[1],"is_last_resort":true}"#).unwrap();
        storage.records.put(&dict, "2", br#"{"is_last_resort":true,"record":[1]}"#).unwrap();
        storage.records.put(&dict, "3", br#"{"is_last_resort":false,"record":[1]}"#).unwrap();
        storage.records.put(&dict, "4", br#"{"record":[1],"is_last_resort": false}"#).unwrap();
        storage.records.put(&dict, "5", br#"{"record":[1],"is_last_resort":false}"#).unwrap();
        let keys = store.aci_protocol_store();
        let ids = || last_resort_ids(&keys).unwrap().into_iter().collect::<std::collections::BTreeSet<_>>();
        assert_eq!(storage.reads_and_tails_of(|| assert_eq!(ids(), [1, 2].into())), (4, 5));
    }

    #[test]
    fn a_one_time_key_damaged_before_its_end_changes_no_answer() {
        let (storage, store) = make();
        storage.put_as_version_1(IdentityType::Aci, 1, true);
        storage.put_as_version_1(IdentityType::Aci, 2, false);
        let dict = dict_kyber_prekey(IdentityType::Aci);
        let mut bytes = storage.records.get(&dict, "2").unwrap().unwrap();
        bytes[500] = b'x';
        storage.records.put(&dict, "2", &bytes).unwrap();
        let keys = store.aci_protocol_store();
        assert_eq!(assert_same_twice(&keys).last_resort, 1);
        assert!(block_on(keys.get_kyber_pre_key(2.into())).is_err());
    }

    #[test]
    fn after_a_failed_write_the_answers_are_those_of_the_storage() {
        for (fault, expected) in
            [(|s: &Storage| &s.put_is_lost, 0), (|s: &Storage| &s.put_reports_an_error, 1)]
                as [(fn(&Storage) -> &AtomicBool, usize); 2]
        {
            let (storage, store) = make();
            storage.put_as_version_1(IdentityType::Aci, 1, false);
            let mut keys = store.aci_protocol_store();
            assert_same_twice(&keys);
            fault(&storage).store(true, Ordering::Relaxed);
            assert!(block_on(keys.store_last_resort_kyber_pre_key(1.into(), &new_key(1))).is_err());
            assert_eq!(assert_same_twice(&keys).last_resort, expected);
        }
    }
}
