use std::sync::Arc;
use std::time::SystemTime;

use base64::prelude::*;
use futures_lite::future::block_on;
use presage::libsignal_service::pre_keys::{KyberPreKeyStoreExt, PreKeysStore};
use presage::libsignal_service::prelude::Uuid;
use presage::libsignal_service::protocol::*;
use presage::store::{ContentsStore, StateStore, Store};
use rand::rng;
use serde::Deserialize;

use crate::tests::fixture_registration;
use crate::{KvBackend, MockBackend, PddbStore};

const SAVED: &str = include_str!("version_1_store.json");
const OWN: &str = "00000000-0000-4000-8000-000000000001";
const GROUP: [u8; 32] = [7; 32];
const DISTRIBUTION: Uuid = Uuid::from_u128(9);

const ANSWERED: &str = "00000000-0000-4000-8000-000000000003";
const FIRST_ANSWER: &str = "00000000-0000-4000-8000-000000000004";
const NO_TRIPLE_RATCHET: &str = "00000000-0000-4000-8000-000000000005";
const STRANGER: &str = "00000000-0000-4000-8000-000000000006";
const PEERS: [&str; 4] = [ANSWERED, FIRST_ANSWER, NO_TRIPLE_RATCHET, STRANGER];

#[derive(Deserialize)]
struct Saved {
    records: Vec<(String, String, String)>,
    peers: Vec<Peer>,
}

#[derive(Deserialize)]
struct Peer {
    name: String,
    identity: String,
    session: String,
    unread: String,
}

fn unb64(text: &str) -> Vec<u8> { BASE64_STANDARD.decode(text).unwrap() }

fn own() -> ProtocolAddress { ProtocolAddress::new(OWN.into(), DeviceId::new(2).unwrap()) }

fn address(name: &str) -> ProtocolAddress { ProtocolAddress::new(name.into(), DeviceId::new(1).unwrap()) }

fn aci(name: &str) -> ServiceId { ServiceId::parse_from_service_id_string(name).unwrap() }

async fn encrypt<S>(keys: &mut S, from: &ProtocolAddress, to: &ProtocolAddress, text: &str) -> Vec<u8>
where
    S: SessionStore + IdentityKeyStore + Clone,
{
    let (mut ids, now) = (keys.clone(), SystemTime::now());
    let sealed = message_encrypt(text.as_bytes(), to, from, keys, &mut ids, now, &mut rng()).await.unwrap();
    sealed.serialize().to_vec()
}

async fn decrypt<S>(keys: &mut S, from: &ProtocolAddress, to: &ProtocolAddress, bytes: &[u8]) -> String
where
    S: ProtocolStore + Clone,
{
    let sealed = match PreKeySignalMessage::try_from(bytes) {
        Ok(first) => CiphertextMessage::PreKeySignalMessage(first),
        Err(_) => CiphertextMessage::SignalMessage(SignalMessage::try_from(bytes).unwrap()),
    };
    let (mut ids, mut one_time, signed, mut kyber) = (keys.clone(), keys.clone(), keys.clone(), keys.clone());
    let text =
        message_decrypt(&sealed, from, to, keys, &mut ids, &mut one_time, &signed, &mut kyber, &mut rng())
            .await;
    String::from_utf8(text.unwrap()).unwrap()
}

fn load() -> (Arc<MockBackend>, PddbStore, Vec<Peer>) {
    let saved: Saved = serde_json::from_str(SAVED).unwrap();
    let backend = Arc::new(MockBackend::new());
    for (dict, key, value) in &saved.records {
        backend.put(dict, key, &unb64(value)).unwrap();
    }
    (backend.clone(), PddbStore::new(backend), saved.peers)
}

#[test]
fn the_account_of_a_version_1_store_is_read() {
    let (_, store, _) = load();
    block_on(async {
        let registration = store.load_registration_data().await.unwrap().unwrap();
        let expected = serde_json::to_value(fixture_registration()).unwrap();
        assert_eq!(serde_json::to_value(&registration).unwrap(), expected);
        assert!(store.sender_certificate().await.unwrap().is_some());
        assert_eq!(store.fetch_master_key().await.unwrap().unwrap().inner, [5; 32]);

        for keys in [store.aci_protocol_store(), store.pni_protocol_store()] {
            keys.get_identity_key_pair().await.unwrap();
            assert_eq!(keys.next_pre_key_id().await.unwrap(), 2);
            assert_eq!(keys.next_signed_pre_key_id().await.unwrap(), 2);
            assert_eq!(keys.next_pq_pre_key_id().await.unwrap(), 3);
            assert_eq!(keys.last_resort_kyber_prekey_id().await.unwrap(), Some(2.into()));
            assert_eq!(keys.load_last_resort_kyber_pre_keys().await.unwrap().len(), 1);
        }
        let sender_key = store.aci_protocol_store().load_sender_key(&address(ANSWERED), DISTRIBUTION).await;
        assert!(sender_key.unwrap().is_some());
    });
}

#[test]
fn the_contents_of_a_version_1_store_are_read() {
    let (_, store, _) = load();
    block_on(async {
        let contact = store.contact_by_id(&aci(ANSWERED)).await.unwrap().unwrap();
        assert_eq!(contact.name, "Alice");
        let key = store.profile_key(&aci(ANSWERED)).await.unwrap().unwrap();
        let profile = store.profile(aci(ANSWERED).raw_uuid(), key).await.unwrap().unwrap();
        assert_eq!(profile.name.unwrap().given_name, "Alice");

        let group = store.group(GROUP).await.unwrap().unwrap();
        assert_eq!((group.title.as_str(), group.revision), ("Friends", 4));
        assert_eq!(group.members.len(), 1);
        assert_eq!(group.disappearing_messages_timer.unwrap().duration, 60);
        assert!(group.access_control.is_some());
    });
}

#[test]
fn the_sessions_of_a_version_1_store_go_on() {
    let (backend, store, peers) = load();
    assert_eq!(peers.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), PEERS);
    block_on(async {
        for peer in &peers {
            let (name, them) = (peer.name.as_str(), address(&peer.name));
            let identity = IdentityKeyPair::try_from(&unb64(&peer.identity)[..]).unwrap();
            let mut theirs = InMemSignalProtocolStore::new(identity, 1).unwrap();
            let session = SessionRecord::deserialize(&unb64(&peer.session)).unwrap();
            theirs.store_session(&own(), &session).await.unwrap();

            let mut keys = store.aci_protocol_store();
            assert_eq!(keys.load_session(&them).await.unwrap().is_none(), name == STRANGER);
            let known = (name != STRANGER).then_some(*identity.identity_key());
            assert_eq!(keys.get_identity(&them).await.unwrap(), known, "{name}");
            assert_eq!(decrypt(&mut keys, &them, &own(), &unb64(&peer.unread)).await, "unread", "{name}");
            for turn in 0..3 {
                store.flush_sessions().unwrap();
                let mut keys = PddbStore::new(backend.clone()).aci_protocol_store();
                let reply = encrypt(&mut keys, &own(), &them, "reply").await;
                keys.store.flush_sessions().unwrap();
                assert_eq!(decrypt(&mut theirs, &own(), &them, &reply).await, "reply", "{name}, {turn}");
                let next = encrypt(&mut theirs, &them, &own(), "next").await;
                let mut keys = PddbStore::new(backend.clone()).aci_protocol_store();
                assert_eq!(decrypt(&mut keys, &them, &own(), &next).await, "next", "{name}, {turn}");
                keys.store.flush_sessions().unwrap();
            }
        }
        let keys = store.aci_protocol_store();
        assert!(keys.get_pre_key(1.into()).await.is_err(), "the stranger used it");
        assert!(keys.get_kyber_pre_key(1.into()).await.is_err(), "the stranger used it");
    });
}
