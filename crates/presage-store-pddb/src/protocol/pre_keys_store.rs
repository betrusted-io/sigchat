use async_trait::async_trait;
use presage::libsignal_service::pre_keys::PreKeysStore;
use presage::libsignal_service::protocol::{KyberPreKeyId, SignalProtocolError, SignedPreKeyId};

use super::{
    PddbProtocolStore,
    kyber_pre_key_store::{count_kyber_pre_keys, max_kyber_pre_key_id, max_last_resort_kyber_pre_key_id},
    pre_key_store::max_pre_key_id,
    signed_pre_key_store::{count_signed_pre_keys, load_signed_pre_key, max_signed_pre_key_id},
};

#[async_trait(?Send)]
impl PreKeysStore for PddbProtocolStore {
    async fn next_pre_key_id(&self) -> Result<u32, SignalProtocolError> {
        Ok(max_pre_key_id(self)?.map(|id| id + 1).unwrap_or(1))
    }

    async fn next_signed_pre_key_id(&self) -> Result<u32, SignalProtocolError> {
        Ok(max_signed_pre_key_id(self)?.map(|id| id + 1).unwrap_or(1))
    }

    async fn next_pq_pre_key_id(&self) -> Result<u32, SignalProtocolError> {
        Ok(max_kyber_pre_key_id(self)?.map(|id| id + 1).unwrap_or(1))
    }

    async fn signed_pre_keys_count(&self) -> Result<usize, SignalProtocolError> {
        count_signed_pre_keys(self)
    }

    async fn kyber_pre_keys_count(&self, last_resort: bool) -> Result<usize, SignalProtocolError> {
        count_kyber_pre_keys(self, last_resort)
    }

    async fn signed_prekey_id(&self) -> Result<Option<SignedPreKeyId>, SignalProtocolError> {
        let Some(id) = max_signed_pre_key_id(self)?.map(SignedPreKeyId::from) else {
            return Ok(None);
        };
        Ok(load_signed_pre_key(self, id)?.map(|_| id))
    }

    async fn last_resort_kyber_prekey_id(&self) -> Result<Option<KyberPreKeyId>, SignalProtocolError> {
        Ok(max_last_resort_kyber_pre_key_id(self)?.map(KyberPreKeyId::from))
    }
}
