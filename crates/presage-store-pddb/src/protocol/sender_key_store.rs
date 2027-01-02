use async_trait::async_trait;
use presage::libsignal_service::prelude::Uuid;
use presage::libsignal_service::protocol::{
    ProtocolAddress, SenderKeyRecord, SenderKeyStore, SignalProtocolError,
};

use super::{PddbProtocolStore, dict_sender_key, protocol_backend_err};
use crate::get_or_absent;

fn sender_key_key(address: &ProtocolAddress, distribution_id: Uuid) -> String {
    format!("{}.{}.{}", address.name(), u32::from(address.device_id()), distribution_id.simple())
}

#[async_trait(?Send)]
impl SenderKeyStore for PddbProtocolStore {
    async fn store_sender_key(
        &mut self,
        sender: &ProtocolAddress,
        distribution_id: Uuid,
        record: &SenderKeyRecord,
    ) -> Result<(), SignalProtocolError> {
        let dict = dict_sender_key(self.identity);
        let key = sender_key_key(sender, distribution_id);
        let bytes = record.serialize()?;
        self.store.backend.put(&dict, &key, &bytes).map_err(protocol_backend_err)
    }

    async fn load_sender_key(
        &mut self,
        sender: &ProtocolAddress,
        distribution_id: Uuid,
    ) -> Result<Option<SenderKeyRecord>, SignalProtocolError> {
        let dict = dict_sender_key(self.identity);
        let key = sender_key_key(sender, distribution_id);
        get_or_absent(&*self.store.backend, &dict, &key, SenderKeyRecord::deserialize)
            .map_err(protocol_backend_err)
    }
}
