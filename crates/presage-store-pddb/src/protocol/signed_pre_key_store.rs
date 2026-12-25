use async_trait::async_trait;
use presage::libsignal_service::protocol::{
    GenericSignedPreKey, SignalProtocolError, SignedPreKeyId, SignedPreKeyRecord, SignedPreKeyStore,
};

use super::{PddbProtocolStore, dict_signed_prekey, protocol_backend_err};
use crate::{get_or_absent, list_keys_as_u32s};

#[async_trait(?Send)]
impl SignedPreKeyStore for PddbProtocolStore {
    async fn get_signed_pre_key(
        &self,
        signed_prekey_id: SignedPreKeyId,
    ) -> Result<SignedPreKeyRecord, SignalProtocolError> {
        load_signed_pre_key(self, signed_prekey_id)?.ok_or(SignalProtocolError::InvalidSignedPreKeyId)
    }

    async fn save_signed_pre_key(
        &mut self,
        signed_prekey_id: SignedPreKeyId,
        record: &SignedPreKeyRecord,
    ) -> Result<(), SignalProtocolError> {
        let dict = dict_signed_prekey(self.identity);
        let key = u32::from(signed_prekey_id).to_string();
        let bytes = record.serialize()?;
        self.store.backend.put(&dict, &key, &bytes).map_err(protocol_backend_err)
    }
}

pub(super) fn load_signed_pre_key(
    store: &PddbProtocolStore,
    id: SignedPreKeyId,
) -> Result<Option<SignedPreKeyRecord>, SignalProtocolError> {
    let dict = dict_signed_prekey(store.identity);
    get_or_absent(&*store.store.backend, &dict, &u32::from(id).to_string(), |bytes| {
        // An empty or shortened record can decode; its keys are then missing.
        let record = SignedPreKeyRecord::deserialize(bytes)?;
        record.key_pair().map(|_| record)
    })
    .map_err(protocol_backend_err)
}

pub(super) fn count_signed_pre_keys(store: &PddbProtocolStore) -> Result<usize, SignalProtocolError> {
    let dict = dict_signed_prekey(store.identity);
    store.store.backend.list_keys(&dict).map(|keys| keys.len()).map_err(protocol_backend_err)
}

pub(super) fn max_signed_pre_key_id(store: &PddbProtocolStore) -> Result<Option<u32>, SignalProtocolError> {
    let dict = dict_signed_prekey(store.identity);
    let ids = list_keys_as_u32s(&*store.store.backend, &dict).map_err(protocol_backend_err)?;
    Ok(ids.into_iter().max())
}
