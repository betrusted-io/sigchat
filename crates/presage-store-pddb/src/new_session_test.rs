use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use futures_lite::future::block_on;
use presage::libsignal_service::pre_keys::KyberPreKeyStoreExt;
use presage::libsignal_service::prelude::Uuid;
use presage::libsignal_service::protocol::*;
use presage::store::{StateStore, Store};

use crate::protocol::{dict_kyber_meta, dict_kyber_prekey, dict_sender_key, dict_session};
use crate::tests::fixture_registration;
use crate::{Error, IdentityType, KvBackend, MockBackend, PddbProtocolStore, PddbStore, is_backend_error};

const PEER: &str = "00000000-0000-4000-8000-000000000003";

#[derive(Debug)]
struct StopsAfter {
    records: Arc<MockBackend>,
    changes_left: Mutex<usize>,
    stopped: Mutex<bool>,
}

impl StopsAfter {
    fn change(&self) -> Result<&MockBackend, Error> {
        let mut left = self.changes_left.lock().unwrap();
        let Some(rest) = left.checked_sub(1) else {
            *self.stopped.lock().unwrap() = true;
            return Err(Error::backend("stopped"));
        };
        *left = rest;
        Ok(&self.records)
    }
}

impl KvBackend for StopsAfter {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, Error> { self.records.get(dict, key) }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> {
        self.change()?.put(dict, key, value)
    }

    fn delete(&self, dict: &str, key: &str) -> Result<(), Error> { self.change()?.delete(dict, key) }

    fn delete_dict(&self, dict: &str) -> Result<(), Error> { self.change()?.delete_dict(dict) }

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, Error> { self.records.list_keys(dict) }
}

fn address(name: &str) -> ProtocolAddress { ProtocolAddress::new(name.into(), DeviceId::new(1).unwrap()) }

async fn linked(records: &Arc<MockBackend>, last_resort: bool) -> PreKeyBundle {
    let mut rng = rand::rng();
    let mut store = PddbStore::new(records.clone());
    store.save_registration_data(&fixture_registration()).await.unwrap();
    let identity = IdentityKeyPair::generate(&mut rng);
    store.set_aci_identity_key_pair(identity).await.unwrap();
    let mut keys = store.aci_protocol_store();
    let (one_time, pair) = (KeyPair::generate(&mut rng), KeyPair::generate(&mut rng));
    let signature =
        identity.private_key().calculate_signature(&pair.public_key.serialize(), &mut rng).unwrap();
    let signed = SignedPreKeyRecord::new(2.into(), Timestamp::from_epoch_millis(0), &pair, &signature);
    let kyber =
        KyberPreKeyRecord::generate(kem::KeyType::Kyber1024, 3.into(), identity.private_key()).unwrap();
    keys.save_signed_pre_key(2.into(), &signed).await.unwrap();
    if last_resort {
        keys.store_last_resort_kyber_pre_key(3.into(), &kyber).await.unwrap();
    } else {
        keys.save_pre_key(1.into(), &PreKeyRecord::new(1.into(), &one_time)).await.unwrap();
        keys.save_kyber_pre_key(3.into(), &kyber).await.unwrap();
    }
    PreKeyBundle::new(
        1,
        DeviceId::new(1).unwrap(),
        (!last_resort).then_some((1.into(), one_time.public_key)),
        2.into(),
        pair.public_key,
        signature.to_vec(),
        3.into(),
        kyber.public_key().unwrap(),
        kyber.signature().unwrap(),
        *identity.identity_key(),
    )
    .unwrap()
}

async fn first_messages(records: &Arc<MockBackend>, last_resort: bool) -> [PreKeySignalMessage; 2] {
    let (mut rng, now) = (rand::rng(), SystemTime::now());
    let bundle = linked(records, last_resort).await;
    let (own, peer) = (address("own"), address(PEER));
    let mut sender = InMemSignalProtocolStore::new(IdentityKeyPair::generate(&mut rng), 1).unwrap();
    let (sessions, identities) = (&mut sender.session_store, &mut sender.identity_store);
    process_prekey_bundle(&own, sessions, identities, &bundle, now, &mut rng).await.unwrap();
    let mut messages = Vec::new();
    for text in ["first", "second"] {
        let sealed =
            message_encrypt(text.as_bytes(), &own, &peer, sessions, identities, now, &mut rng).await.unwrap();
        messages.push(PreKeySignalMessage::try_from(sealed.serialize()).unwrap());
    }
    messages.try_into().unwrap()
}

async fn open(
    keys: &PddbProtocolStore,
    message: &PreKeySignalMessage,
) -> Result<String, SignalProtocolError> {
    let (own, peer) = (address("own"), address(PEER));
    let (mut sessions, mut identities, mut one_time, mut kyber) =
        (keys.clone(), keys.clone(), keys.clone(), keys.clone());
    let text = message_decrypt_prekey(
        message,
        &peer,
        &own,
        &mut sessions,
        &mut identities,
        &mut one_time,
        keys,
        &mut kyber,
        &mut rand::rng(),
    )
    .await?;
    Ok(String::from_utf8(text).unwrap())
}

#[test]
fn after_a_stop_at_any_change_a_new_conversation_can_be_read() {
    for last_resort in [false, true] {
        for changes in 0.. {
            let records = Arc::new(MockBackend::new());
            let [first, second] = block_on(first_messages(&records, last_resort));
            let backend = Arc::new(StopsAfter {
                records: records.clone(),
                changes_left: Mutex::new(changes),
                stopped: Mutex::new(false),
            });
            let store = PddbStore::new(backend.clone());
            let shown = block_on(open(&store.aci_protocol_store(), &first)).is_ok();
            let saved = store.flush_sessions().is_ok();

            let keys = PddbStore::new(records.clone()).aci_protocol_store();
            let case = format!("last resort {last_resort}, stopped after {changes}");
            if records.list_keys(&dict_session(IdentityType::Aci)).unwrap().is_empty() {
                assert_eq!(block_on(open(&keys, &first)).expect(&case), "first");
            } else {
                assert!(shown, "{case}");
                assert!(matches!(
                    block_on(open(&keys, &first)),
                    Err(SignalProtocolError::DuplicatedMessage(..))
                ));
            }
            assert_eq!(block_on(open(&keys, &second)).expect(&case), "second");
            if !*backend.stopped.lock().unwrap() {
                assert!(shown && saved);
                let count = |dict: String| records.list_keys(&dict).unwrap().len();
                let left = [dict_kyber_prekey, dict_kyber_meta].map(|dict| count(dict(IdentityType::Aci)));
                assert_eq!(left, if last_resort { [1, 1] } else { [0, 0] }, "the prekey is used up");
                assert!(block_on(keys.get_pre_key(1.into())).is_err());
                break;
            }
        }
    }
}

async fn send(
    backend: Arc<dyn KvBackend>,
    bundle: &PreKeyBundle,
    text: &str,
) -> Result<PreKeySignalMessage, SignalProtocolError> {
    send_from(&PddbStore::new(backend), bundle, text).await
}

async fn send_from(
    store: &PddbStore,
    bundle: &PreKeyBundle,
    text: &str,
) -> Result<PreKeySignalMessage, SignalProtocolError> {
    let (own, peer) = (address("own"), address(PEER));
    let (mut rng, now) = (rand::rng(), SystemTime::now());
    let _sending = store.sending();
    let (mut sessions, mut identities) = (store.aci_protocol_store(), store.aci_protocol_store());
    if sessions.load_session(&own).await?.is_none() {
        process_prekey_bundle(&own, &mut sessions, &mut identities, bundle, now, &mut rng).await?;
    }
    let text = text.as_bytes();
    let sealed = message_encrypt(text, &own, &peer, &mut sessions, &mut identities, now, &mut rng).await?;
    PreKeySignalMessage::try_from(sealed.serialize())
}

#[test]
fn after_a_stop_at_any_change_of_a_send_the_next_message_can_be_read() {
    for known in [false, true] {
        for arrives in [false, true] {
            block_on(stops_in_a_send(known, arrives));
        }
    }
}

async fn stops_in_a_send(known: bool, arrives: bool) {
    for changes in 0.. {
        let (at_peer, records) = (Arc::new(MockBackend::new()), Arc::new(MockBackend::new()));
        let bundle = linked(&at_peer, true).await;
        linked(&records, true).await;
        let reader = PddbStore::new(at_peer).aci_protocol_store();
        if known {
            let before = send(records.clone(), &bundle, "before").await.unwrap();
            assert_eq!(open(&reader, &before).await.unwrap(), "before");
        }
        let backend = Arc::new(StopsAfter {
            records: records.clone(),
            changes_left: Mutex::new(changes),
            stopped: Mutex::new(false),
        });
        let sent = send(backend.clone(), &bundle, "first").await;
        let stopped = *backend.stopped.lock().unwrap();
        let case = format!("known {known}, arrives {arrives}, stopped after {changes}");
        assert_eq!(sent.is_ok(), !stopped, "{case}");
        if let Ok(first) = sent
            && arrives
        {
            assert_eq!(open(&reader, &first).await.expect(&case), "first");
        }
        let next = send(records, &bundle, "second").await.unwrap();
        assert_eq!(open(&reader, &next).await.expect(&case), "second");
        if !stopped {
            assert_eq!(changes, if known { 1 } else { 2 }, "the session, and a new contact's key");
            break;
        }
    }
}

#[test]
fn a_message_taken_back_can_be_read_again() { block_on(taken_back()); }

async fn taken_back() {
    let records = Arc::new(MockBackend::new());
    let [first, second] = first_messages(&records, false).await;
    let store = PddbStore::new(records.clone());
    let keys = store.aci_protocol_store();
    store.message_arrives().unwrap();
    assert_eq!(open(&keys, &first).await.unwrap(), "first");
    let (peer, group, mut rng) = (address(PEER), Uuid::from_u128(7), rand::rng());
    create_sender_key_distribution_message(&peer, group, &mut keys.clone(), &mut rng).await.unwrap();
    store.take_back_message().unwrap();
    assert_eq!(store.flush_sessions().unwrap(), 0, "nothing is left to write");
    assert!(records.list_keys(&dict_sender_key(IdentityType::Aci)).unwrap().is_empty());
    assert!(keys.get_pre_key(1.into()).await.is_ok(), "the prekey is not used");

    assert_eq!(open(&keys, &first).await.unwrap(), "first");
    store.message_arrives().unwrap();
    assert_eq!(open(&keys, &second).await.unwrap(), "second");
    store.take_back_message().unwrap();
    assert_eq!(store.flush_sessions().unwrap(), 1, "the message before it stays read");
    let restarted = PddbStore::new(records).aci_protocol_store();
    for keys in [keys, restarted] {
        assert!(matches!(open(&keys, &first).await, Err(SignalProtocolError::DuplicatedMessage(..))));
        assert_eq!(open(&keys, &second).await.unwrap(), "second");
    }
}

async fn open_group(
    store: &PddbStore,
    first: &PreKeySignalMessage,
    group_key: &SenderKeyDistributionMessage,
    sealed: &SenderKeyMessage,
) -> Result<Vec<u8>, SignalProtocolError> {
    let (peer, mut keys) = (address(PEER), store.aci_protocol_store());
    if open(&keys, first).await.is_ok() {
        process_sender_key_distribution_message(&peer, group_key, &mut keys).await?;
    }
    group_decrypt(sealed.serialized(), &mut keys, &peer).await
}

#[test]
fn a_group_message_can_be_read_once_a_message_taken_back_is() { block_on(group_behind_taken_back()); }

async fn group_behind_taken_back() {
    let (peer, group, mut rng) = (address(PEER), Uuid::from_u128(7), rand::rng());
    let records = Arc::new(MockBackend::new());
    let [first, _] = first_messages(&records, false).await;
    let mut sender = InMemSignalProtocolStore::new(IdentityKeyPair::generate(&mut rng), 1).unwrap();
    let group_key =
        create_sender_key_distribution_message(&peer, group, &mut sender, &mut rng).await.unwrap();
    let hi = group_encrypt(&mut sender, &peer, group, b"hi", &mut rng).await.unwrap();

    let store = PddbStore::new(records);
    let mut keys = store.aci_protocol_store();
    store.message_arrives().unwrap();
    assert_eq!(open(&keys, &first).await.unwrap(), "first");
    process_sender_key_distribution_message(&peer, &group_key, &mut keys).await.unwrap();
    store.take_back_message().unwrap();
    let error = group_decrypt(hi.serialized(), &mut keys, &peer).await.unwrap_err();
    assert!(!is_backend_error(&error), "the group key is missing, no fault of the storage: {error}");
    assert_eq!(open_group(&store, &first, &group_key, &hi).await.unwrap(), b"hi");
}

#[test]
fn after_a_stop_at_any_change_a_new_group_can_be_read() { block_on(stops_in_a_group()); }

async fn stops_in_a_group() {
    let (peer, group, mut rng) = (address(PEER), Uuid::from_u128(7), rand::rng());
    for changes in 0.. {
        let records = Arc::new(MockBackend::new());
        let [first, _] = first_messages(&records, false).await;
        let mut sender = InMemSignalProtocolStore::new(IdentityKeyPair::generate(&mut rng), 1).unwrap();
        let group_key =
            create_sender_key_distribution_message(&peer, group, &mut sender, &mut rng).await.unwrap();
        let hi = group_encrypt(&mut sender, &peer, group, b"hi", &mut rng).await.unwrap();
        let next = group_encrypt(&mut sender, &peer, group, b"next", &mut rng).await.unwrap();

        let backend = Arc::new(StopsAfter {
            records: records.clone(),
            changes_left: Mutex::new(changes),
            stopped: Mutex::new(false),
        });
        let store = PddbStore::new(backend.clone());
        let shown = open_group(&store, &first, &group_key, &hi).await.is_ok();
        let count = |dict: String| records.list_keys(&dict).unwrap().len();
        assert_eq!(count(dict_sender_key(IdentityType::Aci)), 0, "nothing is written before the save");
        let saved = store.flush_sessions().is_ok();

        let restarted = PddbStore::new(records.clone());
        let written = count(dict_sender_key(IdentityType::Aci)) == 1;
        match open_group(&restarted, &first, &group_key, &hi).await {
            Ok(text) => assert!(text == b"hi" && !written, "stopped after {changes}"),
            Err(SignalProtocolError::DuplicatedMessage(..)) => {
                assert!(shown && written, "stopped after {changes}")
            }
            Err(e) => panic!("stopped after {changes}: {e}"),
        }
        let mut keys = restarted.aci_protocol_store();
        assert_eq!(group_decrypt(next.serialized(), &mut keys, &peer).await.unwrap(), b"next");
        if !*backend.stopped.lock().unwrap() {
            assert!(shown && saved && written);
            break;
        }
    }
}

#[test]
fn a_send_leaves_the_group_message_of_another_for_the_save() { block_on(group_message_beside_a_send()); }

async fn group_message_beside_a_send() {
    let (peer, group, mut rng) = (address(PEER), Uuid::from_u128(7), rand::rng());
    let (at_own, records) = (Arc::new(MockBackend::new()), Arc::new(MockBackend::new()));
    let bundle = linked(&at_own, true).await;
    linked(&records, true).await;
    let mut sender = InMemSignalProtocolStore::new(IdentityKeyPair::generate(&mut rng), 1).unwrap();
    let group_key =
        create_sender_key_distribution_message(&peer, group, &mut sender, &mut rng).await.unwrap();
    let store = PddbStore::new(records.clone());
    let mut keys = store.aci_protocol_store();
    process_sender_key_distribution_message(&peer, &group_key, &mut keys).await.unwrap();
    store.flush_sessions().unwrap();
    let hi = group_encrypt(&mut sender, &peer, group, b"hi", &mut rng).await.unwrap();
    assert_eq!(group_decrypt(hi.serialized(), &mut keys, &peer).await.unwrap(), b"hi");

    send_from(&store, &bundle, "to another").await.unwrap();
    let mut restarted = PddbStore::new(records).aci_protocol_store();
    assert_eq!(group_decrypt(hi.serialized(), &mut restarted, &peer).await.unwrap(), b"hi");
}

#[test]
fn what_a_send_has_written_is_not_taken_back() { block_on(send_before_taking_back()); }

async fn send_before_taking_back() {
    let (at_own, records) = (Arc::new(MockBackend::new()), Arc::new(MockBackend::new()));
    let bundle = linked(&at_own, true).await;
    linked(&records, true).await;
    let reader = PddbStore::new(at_own).aci_protocol_store();
    let store = PddbStore::new(records);
    send_from(&store, &bundle, "before").await.unwrap();
    store.message_arrives().unwrap();
    let first = send_from(&store, &bundle, "first").await.unwrap();
    store.take_back_message().unwrap();
    let second = send_from(&store, &bundle, "second").await.unwrap();
    assert_eq!(open(&reader, &first).await.unwrap(), "first");
    assert_eq!(open(&reader, &second).await.unwrap(), "second");
}

#[test]
fn a_used_prekey_of_either_identity_leaves_the_storage() {
    block_on(async {
        for identity in [IdentityType::Aci, IdentityType::Pni] {
            let records = Arc::new(MockBackend::new());
            let store = PddbStore::new(records.clone());
            let mut keys = PddbProtocolStore::new(store.clone(), identity);
            let pair = KeyPair::generate(&mut rand::rng());
            for id in [1, 2] {
                keys.save_pre_key(id.into(), &PreKeyRecord::new(id.into(), &pair)).await.unwrap();
            }
            keys.remove_pre_key(1.into()).await.unwrap();
            store.flush_sessions().unwrap();

            let keys = PddbProtocolStore::new(PddbStore::new(records), identity);
            assert!(keys.get_pre_key(1.into()).await.is_err(), "{identity}");
            assert!(keys.get_pre_key(2.into()).await.is_ok(), "{identity}");
        }
    });
}

#[test]
fn a_new_key_with_the_number_of_a_used_one_stays() {
    block_on(async {
        let store = PddbStore::with_mock_backend();
        let mut keys = store.aci_protocol_store();
        let pair = KeyPair::generate(&mut rand::rng());
        let kyber =
            KyberPreKeyRecord::generate(kem::KeyType::Kyber1024, 1.into(), &pair.private_key).unwrap();
        for _ in 0..2 {
            keys.save_pre_key(1.into(), &PreKeyRecord::new(1.into(), &pair)).await.unwrap();
            keys.save_kyber_pre_key(1.into(), &kyber).await.unwrap();
            store.flush_sessions().unwrap();
            assert!(keys.get_pre_key(1.into()).await.is_ok());
            assert!(keys.get_kyber_pre_key(1.into()).await.is_ok());

            keys.remove_pre_key(1.into()).await.unwrap();
            keys.mark_kyber_pre_key_used(1.into(), 1.into(), &pair.public_key).await.unwrap();
            assert!(keys.get_pre_key(1.into()).await.is_err());
            assert!(keys.get_kyber_pre_key(1.into()).await.is_err());
        }
    });
}
