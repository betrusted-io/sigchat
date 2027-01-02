use presage::libsignal_service::prelude::MasterKey;
use presage::libsignal_service::protocol::{IdentityKeyPair, SenderCertificate};
use presage::manager::RegistrationData;
use presage::store::StateStore;

use crate::{Error, PddbStore, backend_get_json, backend_put_json, get_or_absent};

pub(crate) const DICT: &str = "signal.state";

pub(crate) const KEY_REGISTRATION: &str = "registration";
const KEY_ACI_IDENTITY_KEY_PAIR: &str = "aci_identity_key_pair";
const KEY_PNI_IDENTITY_KEY_PAIR: &str = "pni_identity_key_pair";
const KEY_SENDER_CERTIFICATE: &str = "sender_certificate";
const KEY_MASTER_KEY: &str = "master_key";

impl StateStore for PddbStore {
    type StateStoreError = Error;

    async fn load_registration_data(&self) -> Result<Option<RegistrationData>, Error> {
        backend_get_json(&*self.backend, DICT, KEY_REGISTRATION)
    }

    async fn set_aci_identity_key_pair(&self, key_pair: IdentityKeyPair) -> Result<(), Error> {
        let bytes = key_pair.serialize();
        self.backend.put(DICT, KEY_ACI_IDENTITY_KEY_PAIR, &bytes)?;
        Ok(())
    }

    async fn set_pni_identity_key_pair(&self, key_pair: IdentityKeyPair) -> Result<(), Error> {
        let bytes = key_pair.serialize();
        self.backend.put(DICT, KEY_PNI_IDENTITY_KEY_PAIR, &bytes)?;
        Ok(())
    }

    async fn save_registration_data(&mut self, state: &RegistrationData) -> Result<(), Error> {
        backend_put_json(&*self.backend, DICT, KEY_REGISTRATION, state)
    }

    async fn sender_certificate(&self) -> Result<Option<SenderCertificate>, Error> {
        get_or_absent(&*self.backend, DICT, KEY_SENDER_CERTIFICATE, SenderCertificate::deserialize)
    }

    async fn save_sender_certificate(&self, certificate: &SenderCertificate) -> Result<(), Error> {
        let bytes = certificate.serialized()?;
        if let Err(e) = self.backend.put(DICT, KEY_SENDER_CERTIFICATE, bytes) {
            tracing::warn!("sender certificate not stored: {e}");
        }
        Ok(())
    }

    async fn is_registered(&self) -> bool { self.load_registration_data().await.ok().flatten().is_some() }

    async fn clear_registration(&mut self) -> Result<(), Error> {
        self.backend.delete_dict(DICT)?;
        Ok(())
    }

    async fn fetch_master_key(&self) -> Result<Option<MasterKey>, Error> {
        match self.backend.get(DICT, KEY_MASTER_KEY)? {
            Some(bytes) => MasterKey::from_slice(&bytes)
                .map(Some)
                .map_err(|e| Error::Decode(format!("master key length: {e}"))),
            None => Ok(None),
        }
    }

    async fn store_master_key(&self, master_key: Option<&MasterKey>) -> Result<(), Error> {
        match master_key {
            Some(k) => self.backend.put(DICT, KEY_MASTER_KEY, &k.inner)?,
            None => self.backend.delete(DICT, KEY_MASTER_KEY)?,
        }
        Ok(())
    }
}
