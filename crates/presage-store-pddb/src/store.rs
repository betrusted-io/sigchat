use presage::store::{ContentsStore, StateStore, Store};

use crate::{Error, IdentityType, PddbProtocolStore, PddbStore};

impl Store for PddbStore {
    type AciStore = PddbProtocolStore;
    type Error = Error;
    type PniStore = PddbProtocolStore;

    async fn clear(&mut self) -> Result<(), <Self as StateStore>::StateStoreError> {
        self.clear_registration().await?;
        self.clear_contents().await?;
        for identity in [IdentityType::Aci, IdentityType::Pni] {
            self.backend.delete_dict(&crate::protocol::dict_session(identity))?;
            self.backend.delete_dict(&crate::protocol::dict_identity(identity))?;
            self.backend.delete_dict(&crate::protocol::dict_prekey_bundle(identity))?;
            self.backend.delete_dict(&crate::protocol::dict_signed_prekey(identity))?;
            self.backend.delete_dict(&crate::protocol::dict_kyber_prekey(identity))?;
            self.backend.delete_dict(&crate::protocol::dict_kyber_meta(identity))?;
            self.backend.delete_dict(&crate::protocol::dict_sender_key(identity))?;
        }

        if let Ok(mut cache) = self.session_cache.lock() {
            cache.clear();
        }
        if let Ok(mut dirty) = self.session_dirty.lock() {
            dirty.clear();
        }
        if let Ok(mut last_resort) = self.kyber_last_resort.lock() {
            last_resort.clear();
        }
        if let Ok(mut used) = self.used_keys.lock() {
            *used = Default::default();
        }
        if let Ok(mut sender_keys) = self.new_sender_keys.lock() {
            sender_keys.clear();
        }
        if let Ok(mut before) = self.before_message.lock() {
            *before = None;
        }

        Ok(())
    }

    fn aci_protocol_store(&self) -> Self::AciStore { PddbProtocolStore::new(self.clone(), IdentityType::Aci) }

    fn pni_protocol_store(&self) -> Self::PniStore { PddbProtocolStore::new(self.clone(), IdentityType::Pni) }
}
