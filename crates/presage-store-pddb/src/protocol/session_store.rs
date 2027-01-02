use std::collections::HashMap;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use presage::libsignal_service::protocol::{
    ProtocolAddress, SessionRecord, SessionStore, SignalProtocolError,
};

use super::{IdentityType, PddbProtocolStore, dict_session, protocol_backend_err};
use crate::{Error, KvBackend, get_or_absent, log_id};

pub(crate) type SessionKey = (IdentityType, String, u32);

pub(crate) fn session_key(identity: IdentityType, address: &ProtocolAddress) -> SessionKey {
    (identity, address.name().to_string(), u32::from(address.device_id()))
}

pub(crate) type SessionBundle = HashMap<u32, Vec<u8>>;

const SESSION_BUNDLE_VERSION_BINCODE_V1: u8 = 0x01;

pub(crate) fn serialize_session_bundle(bundle: &SessionBundle) -> Result<Vec<u8>, Error> {
    let body = bincode::serialize(bundle).map_err(Error::encode)?;
    let mut out = Vec::with_capacity(1 + body.len());
    out.push(SESSION_BUNDLE_VERSION_BINCODE_V1);
    out.extend_from_slice(&body);
    Ok(out)
}

pub(crate) fn deserialize_session_bundle(bytes: &[u8]) -> Result<SessionBundle, Error> {
    match bytes.first() {
        Some(&SESSION_BUNDLE_VERSION_BINCODE_V1) => {
            bincode::deserialize(&bytes[1..]).map_err(|e| Error::Decode(e.to_string()))
        }
        _ => serde_json::from_slice(bytes).map_err(Error::from),
    }
}

pub(crate) fn backend_get_session_bundle(
    backend: &dyn KvBackend,
    dict: &str,
    key: &str,
) -> Result<Option<SessionBundle>, Error> {
    get_or_absent(backend, dict, key, deserialize_session_bundle)
}

pub(crate) fn backend_put_session_bundle(
    backend: &dyn KvBackend,
    dict: &str,
    key: &str,
    bundle: &SessionBundle,
) -> Result<(), Error> {
    let bytes = serialize_session_bundle(bundle)?;
    backend.put(dict, key, &bytes)
}

pub(crate) fn backend_get_session_bundle_protocol(
    backend: &dyn KvBackend,
    dict: &str,
    key: &str,
) -> Result<Option<SessionBundle>, SignalProtocolError> {
    backend_get_session_bundle(backend, dict, key).map_err(protocol_backend_err)
}

pub(crate) fn backend_put_session_bundle_protocol(
    backend: &dyn KvBackend,
    dict: &str,
    key: &str,
    bundle: &SessionBundle,
) -> Result<(), SignalProtocolError> {
    let bytes = serialize_session_bundle(bundle)
        .map_err(|e| SignalProtocolError::InvalidState("encode session bundle", e.to_string()))?;
    backend.put(dict, key, &bytes).map_err(protocol_backend_err)
}

#[async_trait(?Send)]
impl SessionStore for PddbProtocolStore {
    async fn load_session(
        &self,
        address: &ProtocolAddress,
    ) -> Result<Option<SessionRecord>, SignalProtocolError> {
        let key = session_key(self.identity, address);

        {
            let cache = self
                .store
                .session_cache
                .lock()
                .map_err(|_| SignalProtocolError::InvalidState("session cache", "poisoned".into()))?;
            if let Some(rec) = cache.get(&key) {
                return Ok(Some(rec.clone()));
            }
        }

        let dict = dict_session(self.identity);
        let Some(bundle) = backend_get_session_bundle_protocol(&*self.store.backend, &dict, &key.1)? else {
            return Ok(None);
        };

        let mut cache = self
            .store
            .session_cache
            .lock()
            .map_err(|_| SignalProtocolError::InvalidState("session cache", "poisoned".into()))?;
        for (dev_id, ser) in &bundle {
            let cache_key = (self.identity, key.1.clone(), *dev_id);
            if cache.contains_key(&cache_key) {
                continue;
            }
            match SessionRecord::deserialize(ser) {
                Ok(record) => {
                    cache.insert(cache_key, record);
                }
                Err(_) => tracing::warn!(
                    "{dict}/{}: device {dev_id}: {} bytes are no session, read as absent",
                    log_id(&key.1),
                    ser.len()
                ),
            }
        }
        Ok(cache.get(&key).cloned())
    }

    async fn store_session(
        &mut self,
        address: &ProtocolAddress,
        record: &SessionRecord,
    ) -> Result<(), SignalProtocolError> {
        let key = session_key(self.identity, address);
        let mut cache = self
            .store
            .session_cache
            .lock()
            .map_err(|_| SignalProtocolError::InvalidState("session cache", "poisoned".into()))?;
        let old = cache.insert(key.clone(), record.clone());
        let is_step =
            old.as_ref().is_some_and(|old| old.alice_base_key().ok() == record.alice_base_key().ok());
        let mut dirty = self
            .store
            .session_dirty
            .lock()
            .map_err(|_| SignalProtocolError::InvalidState("session dirty", "poisoned".into()))?;
        dirty.insert(key.clone());
        let mut before = self
            .store
            .before_message
            .lock()
            .map_err(|_| SignalProtocolError::InvalidState("before message", "poisoned".into()))?;
        if let Some(before) = before.as_mut() {
            before.sessions.entry(key.clone()).or_insert(old);
        }
        drop((cache, dirty, before));
        if is_step && self.store.sending.load(Ordering::Relaxed) {
            self.store.write_sessions_before_sending(&key).map_err(protocol_backend_err)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_bundle() -> SessionBundle {
        let mut b: SessionBundle = HashMap::new();
        b.insert(1, vec![0x10, 0x20, 0x30, 0x40]);
        b.insert(2, vec![0xff; 256]);
        b.insert(7, b"hello".to_vec());
        b
    }

    #[test]
    fn bincode_roundtrip() {
        let b = sample_bundle();
        let bytes = serialize_session_bundle(&b).expect("serialize");
        assert_eq!(
            bytes.first(),
            Some(&SESSION_BUNDLE_VERSION_BINCODE_V1),
            "bincode-encoded blob must start with the version byte"
        );
        let decoded = deserialize_session_bundle(&bytes).expect("deserialize");
        assert_eq!(b, decoded);
    }

    #[test]
    fn legacy_json_decodes() {
        let legacy_json = br#"{"1":[16,32,48,64],"7":[104,101,108,108,111]}"#;
        let decoded = deserialize_session_bundle(legacy_json).expect("legacy decode");
        assert_eq!(decoded.get(&1), Some(&vec![16u8, 32, 48, 64]));
        assert_eq!(decoded.get(&7), Some(&b"hello".to_vec()));
    }

    #[test]
    fn empty_bundle_roundtrips() {
        let b: SessionBundle = HashMap::new();
        let bytes = serialize_session_bundle(&b).expect("serialize");
        let decoded = deserialize_session_bundle(&bytes).expect("deserialize");
        assert!(decoded.is_empty());
    }

    #[test]
    fn bincode_is_substantially_smaller_than_json() {
        let mut b: SessionBundle = HashMap::new();
        for dev in 1u32..=5 {
            b.insert(dev, vec![0xAB; 250]);
        }
        let bincode_bytes = serialize_session_bundle(&b).expect("serialize");
        let json_bytes = serde_json::to_vec(&b).expect("json serialize");
        assert!(
            bincode_bytes.len() * 2 < json_bytes.len(),
            "bincode should be at least 2× smaller than JSON for byte-array values: \
             bincode={}, json={}",
            bincode_bytes.len(),
            json_bytes.len()
        );
    }
}
