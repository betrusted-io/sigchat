use async_trait::async_trait;
use presage::libsignal_service::prelude::SessionStoreExt;
use presage::libsignal_service::protocol::{DeviceId, ProtocolAddress, ServiceId, SignalProtocolError};
use presage::libsignal_service::push_service::DEFAULT_DEVICE_ID;

use super::session_store::{
    backend_get_session_bundle_protocol, backend_put_session_bundle_protocol, session_key,
};
use super::{PddbProtocolStore, dict_session, protocol_backend_err};

#[async_trait(?Send)]
impl SessionStoreExt for PddbProtocolStore {
    async fn get_sub_device_sessions(&self, name: &ServiceId) -> Result<Vec<DeviceId>, SignalProtocolError> {
        let uuid = name.raw_uuid().to_string();
        let main: u32 = u32::from(*DEFAULT_DEVICE_ID);

        let mut device_ids: Vec<u32> = Vec::new();

        {
            let cache = self
                .store
                .session_cache
                .lock()
                .map_err(|_| SignalProtocolError::InvalidState("session cache", "poisoned".into()))?;
            for ((id_kind, addr, dev), _) in cache.iter() {
                if *id_kind == self.identity && addr == &uuid && *dev != main {
                    device_ids.push(*dev);
                }
            }
        }

        let dict = dict_session(self.identity);
        if let Some(bundle) = backend_get_session_bundle_protocol(&*self.store.backend, &dict, &uuid)? {
            for dev in bundle.keys() {
                if *dev != main {
                    device_ids.push(*dev);
                }
            }
        }

        device_ids.sort_unstable();
        device_ids.dedup();
        Ok(device_ids.into_iter().filter_map(|d| DeviceId::try_from(d).ok()).collect())
    }

    async fn delete_session(&self, address: &ProtocolAddress) -> Result<(), SignalProtocolError> {
        let key = session_key(self.identity, address);
        {
            let mut cache = self
                .store
                .session_cache
                .lock()
                .map_err(|_| SignalProtocolError::InvalidState("session cache", "poisoned".into()))?;
            cache.remove(&key);
        }
        {
            let mut dirty = self
                .store
                .session_dirty
                .lock()
                .map_err(|_| SignalProtocolError::InvalidState("session dirty", "poisoned".into()))?;
            dirty.remove(&key);
        }

        let dict = dict_session(self.identity);
        let Some(mut bundle) = backend_get_session_bundle_protocol(&*self.store.backend, &dict, &key.1)?
        else {
            return Ok(());
        };
        if bundle.remove(&key.2).is_none() {
            return Ok(());
        }
        if bundle.is_empty() {
            self.store.backend.delete(&dict, &key.1).map_err(protocol_backend_err)?;
        } else {
            backend_put_session_bundle_protocol(&*self.store.backend, &dict, &key.1, &bundle)?;
        }
        Ok(())
    }

    async fn delete_all_sessions(&self, address: &ServiceId) -> Result<usize, SignalProtocolError> {
        use std::collections::HashSet;

        let uuid = address.raw_uuid().to_string();
        let dict = dict_session(self.identity);
        let mut affected: HashSet<u32> = HashSet::new();

        {
            let mut cache = self
                .store
                .session_cache
                .lock()
                .map_err(|_| SignalProtocolError::InvalidState("session cache", "poisoned".into()))?;
            let mut dirty = self
                .store
                .session_dirty
                .lock()
                .map_err(|_| SignalProtocolError::InvalidState("session dirty", "poisoned".into()))?;
            cache.retain(|(id_kind, addr, dev), _| {
                let drop = *id_kind == self.identity && addr == &uuid;
                if drop {
                    affected.insert(*dev);
                    dirty.remove(&(*id_kind, addr.clone(), *dev));
                }
                !drop
            });
        }

        if let Some(bundle) = backend_get_session_bundle_protocol(&*self.store.backend, &dict, &uuid)? {
            for dev in bundle.keys() {
                affected.insert(*dev);
            }
            self.store.backend.delete(&dict, &uuid).map_err(protocol_backend_err)?;
        }

        Ok(affected.len())
    }
}
