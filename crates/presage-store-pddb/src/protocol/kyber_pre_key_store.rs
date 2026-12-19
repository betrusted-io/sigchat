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
use crate::list_keys_as_u32s;

#[derive(Serialize, Deserialize)]
pub(super) struct KyberStored {
    pub(super) record: Vec<u8>,
    pub(super) is_last_resort: bool,
}

pub(super) fn store_envelope(
    proto: &PddbProtocolStore,
    id: KyberPreKeyId,
    record: &KyberPreKeyRecord,
    is_last_resort: bool,
) -> Result<(), SignalProtocolError> {
    let dict = dict_kyber_prekey(proto.identity);
    let key = u32::from(id).to_string();
    let envelope = KyberStored { record: record.serialize()?, is_last_resort };
    backend_put_json_protocol(&*proto.store.backend, &dict, &key, &envelope, "encode kyber envelope")
}

pub(super) fn load_envelope(
    proto: &PddbProtocolStore,
    id: KyberPreKeyId,
) -> Result<Option<KyberStored>, SignalProtocolError> {
    let dict = dict_kyber_prekey(proto.identity);
    let key = u32::from(id).to_string();
    backend_get_json_protocol(&*proto.store.backend, &dict, &key, "decode kyber envelope")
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

        if envelope.is_last_resort {
            let dict = dict_kyber_meta(self.identity);
            let key = format!("{}.{}", u32::from(kyber_prekey_id), u32::from(ec_prekey_id));
            let new_base_bytes = base_key.serialize();

            if let Some(prior) = self.store.backend.get(&dict, &key).map_err(protocol_backend_err)? {
                if prior == new_base_bytes.as_ref() {
                    return Err(SignalProtocolError::InvalidMessage(
                        CiphertextMessageType::PreKey,
                        "reused base key",
                    ));
                }
            }
            self.store.backend.put(&dict, &key, &new_base_bytes).map_err(protocol_backend_err)?;
        } else {
            let dict = dict_kyber_prekey(self.identity);
            let key = u32::from(kyber_prekey_id).to_string();
            self.store.backend.delete(&dict, &key).map_err(protocol_backend_err)?;
        }

        Ok(())
    }
}

pub(super) fn count_kyber_pre_keys(
    store: &PddbProtocolStore,
    last_resort_only: bool,
) -> Result<usize, SignalProtocolError> {
    let dict = dict_kyber_prekey(store.identity);
    let ids = list_keys_as_u32s(&*store.store.backend, &dict).map_err(protocol_backend_err)?;
    if !last_resort_only {
        return Ok(ids.len());
    }
    let mut count = 0_usize;
    for id in ids {
        if let Some(env) = load_envelope(store, KyberPreKeyId::from(id))? {
            if env.is_last_resort {
                count += 1;
            }
        }
    }
    Ok(count)
}

pub(super) fn max_kyber_pre_key_id(store: &PddbProtocolStore) -> Result<Option<u32>, SignalProtocolError> {
    let dict = dict_kyber_prekey(store.identity);
    let ids = list_keys_as_u32s(&*store.store.backend, &dict).map_err(protocol_backend_err)?;
    Ok(ids.into_iter().max())
}

pub(super) fn max_last_resort_kyber_pre_key_id(
    store: &PddbProtocolStore,
) -> Result<Option<u32>, SignalProtocolError> {
    let dict = dict_kyber_prekey(store.identity);
    let ids = list_keys_as_u32s(&*store.store.backend, &dict).map_err(protocol_backend_err)?;
    let mut best: Option<u32> = None;
    for id in ids {
        if let Some(env) = load_envelope(store, KyberPreKeyId::from(id))? {
            if env.is_last_resort {
                best = Some(best.map_or(id, |b| b.max(id)));
            }
        }
    }
    Ok(best)
}
