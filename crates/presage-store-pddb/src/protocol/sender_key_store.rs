use std::collections::HashMap;
use std::sync::MutexGuard;

use async_trait::async_trait;
use presage::libsignal_service::prelude::Uuid;
use presage::libsignal_service::protocol::{
    ProtocolAddress, SenderKeyRecord, SenderKeyStore, SignalProtocolError,
};

use super::{IdentityType, PddbProtocolStore, dict_sender_key, protocol_backend_err};
use crate::get_or_absent;

pub(crate) type NewSenderKeys = HashMap<(IdentityType, String), Vec<u8>>;

fn sender_key_key(address: &ProtocolAddress, distribution_id: Uuid) -> String {
    format!("{}.{}.{}", address.name(), u32::from(address.device_id()), distribution_id.simple())
}

pub(crate) fn is_key_of(sender: &str, key: &str) -> bool {
    key.strip_prefix(sender).is_some_and(|rest| rest.starts_with('.'))
}

impl PddbProtocolStore {
    fn new_sender_keys(&self) -> Result<MutexGuard<'_, NewSenderKeys>, SignalProtocolError> {
        self.store
            .new_sender_keys
            .lock()
            .map_err(|_| SignalProtocolError::InvalidState("new sender keys", "poisoned".into()))
    }
}

#[async_trait(?Send)]
impl SenderKeyStore for PddbProtocolStore {
    async fn store_sender_key(
        &mut self,
        sender: &ProtocolAddress,
        distribution_id: Uuid,
        record: &SenderKeyRecord,
    ) -> Result<(), SignalProtocolError> {
        let key = (self.identity, sender_key_key(sender, distribution_id));
        let bytes = record.serialize()?;
        self.new_sender_keys()?.insert(key, bytes);
        Ok(())
    }

    async fn load_sender_key(
        &mut self,
        sender: &ProtocolAddress,
        distribution_id: Uuid,
    ) -> Result<Option<SenderKeyRecord>, SignalProtocolError> {
        let key = (self.identity, sender_key_key(sender, distribution_id));
        if let Some(bytes) = self.new_sender_keys()?.get(&key) {
            return SenderKeyRecord::deserialize(bytes).map(Some);
        }
        let dict = dict_sender_key(self.identity);
        get_or_absent(&*self.store.backend, &dict, &key.1, SenderKeyRecord::deserialize)
            .map_err(protocol_backend_err)
    }
}
