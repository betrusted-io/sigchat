use std::collections::{HashMap, HashSet};

use super::pre_key_store::{load_bundle, save_bundle};
use super::{IdentityType, PddbProtocolStore, dict_kyber_meta, dict_kyber_prekey};
use crate::{Error, PddbStore};

#[derive(Clone, Default)]
pub(crate) struct UsedKeys {
    pub(super) one_time: HashSet<(IdentityType, u32)>,
    pub(super) kyber: HashSet<(IdentityType, u32)>,
    pub(super) base_keys: HashMap<(IdentityType, String), Box<[u8]>>,
}

impl UsedKeys {
    pub(crate) fn write(&mut self, store: &PddbStore) -> Result<(), Error> {
        for (identity, id) in self.kyber.clone() {
            store.backend.delete(&dict_kyber_prekey(identity), &id.to_string())?;
            self.kyber.remove(&(identity, id));
        }
        for ((identity, key), base_key) in self.base_keys.clone() {
            store.backend.put(&dict_kyber_meta(identity), &key, &base_key)?;
            self.base_keys.remove(&(identity, key));
        }
        for identity in [IdentityType::Aci, IdentityType::Pni] {
            if !self.one_time.iter().any(|(i, _)| *i == identity) {
                continue;
            }
            let keys = PddbProtocolStore::new(store.clone(), identity);
            let mut bundle = load_bundle(&keys)?;
            bundle.retain(|(id, _)| !self.one_time.contains(&(identity, *id)));
            save_bundle(&keys, &bundle)?;
            self.one_time.retain(|(i, _)| *i != identity);
        }
        Ok(())
    }
}
