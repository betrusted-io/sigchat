use async_trait::async_trait;
use presage::libsignal_service::protocol::{PreKeyId, PreKeyRecord, PreKeyStore, SignalProtocolError};

use super::{
    PREKEY_BUNDLE_KEY, PddbProtocolStore, backend_get_json_protocol, backend_put_json_protocol,
    dict_prekey_bundle,
};

pub(super) fn load_bundle(store: &PddbProtocolStore) -> Result<Vec<(u32, Vec<u8>)>, SignalProtocolError> {
    let dict = dict_prekey_bundle(store.identity);
    Ok(backend_get_json_protocol::<Vec<(u32, Vec<u8>)>>(&*store.store.backend, &dict, PREKEY_BUNDLE_KEY)?
        .unwrap_or_default())
}

pub(super) fn save_bundle(
    store: &PddbProtocolStore,
    bundle: &[(u32, Vec<u8>)],
) -> Result<(), SignalProtocolError> {
    let dict = dict_prekey_bundle(store.identity);
    backend_put_json_protocol(&*store.store.backend, &dict, PREKEY_BUNDLE_KEY, bundle, "encode prekey bundle")
}

#[async_trait(?Send)]
impl PreKeyStore for PddbProtocolStore {
    async fn get_pre_key(&self, prekey_id: PreKeyId) -> Result<PreKeyRecord, SignalProtocolError> {
        let id: u32 = prekey_id.into();
        if self.used_keys()?.one_time.contains(&(self.identity, id)) {
            return Err(SignalProtocolError::InvalidPreKeyId);
        }
        let bundle = load_bundle(self)?;
        bundle
            .into_iter()
            .find(|(rid, _)| *rid == id)
            .ok_or(SignalProtocolError::InvalidPreKeyId)
            .and_then(|(_, bytes)| PreKeyRecord::deserialize(&bytes))
    }

    async fn save_pre_key(
        &mut self,
        prekey_id: PreKeyId,
        record: &PreKeyRecord,
    ) -> Result<(), SignalProtocolError> {
        let id: u32 = prekey_id.into();
        let bytes = record.serialize()?;
        let mut bundle = load_bundle(self)?;
        if let Some(existing) = bundle.iter_mut().find(|(rid, _)| *rid == id) {
            existing.1 = bytes;
        } else {
            bundle.push((id, bytes));
        }
        save_bundle(self, &bundle)?;
        self.used_keys()?.one_time.remove(&(self.identity, id));
        Ok(())
    }

    async fn remove_pre_key(&mut self, prekey_id: PreKeyId) -> Result<(), SignalProtocolError> {
        self.used_keys()?.one_time.insert((self.identity, prekey_id.into()));
        Ok(())
    }
}

pub(super) fn max_pre_key_id(store: &PddbProtocolStore) -> Result<Option<u32>, SignalProtocolError> {
    Ok(load_bundle(store)?.iter().map(|(id, _)| *id).max())
}
