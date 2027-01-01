use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use presage::libsignal_service::protocol::SessionRecord;

use crate::protocol::sender_key_store::NewSenderKeys;
use crate::protocol::session_store::SessionKey;
use crate::protocol::used_keys::UsedKeys;
use crate::{Error, PddbStore};

pub(crate) struct BeforeMessage {
    pub(crate) sessions: HashMap<SessionKey, Option<SessionRecord>>,
    used_keys: UsedKeys,
    new_sender_keys: NewSenderKeys,
}

fn lock<T>(state: &Mutex<T>) -> Result<MutexGuard<'_, T>, Error> {
    state.lock().map_err(|_| Error::backend("store mutex poisoned"))
}

impl PddbStore {
    pub fn message_arrives(&self) -> Result<(), Error> {
        let before = BeforeMessage {
            sessions: HashMap::new(),
            used_keys: lock(&self.used_keys)?.clone(),
            new_sender_keys: lock(&self.new_sender_keys)?.clone(),
        };
        *lock(&self.before_message)? = Some(before);
        Ok(())
    }

    pub(crate) fn keep_sessions(&self, of: &SessionKey) -> Result<(), Error> {
        if let Some(before) = lock(&self.before_message)?.as_mut() {
            before.sessions.retain(|(identity, name, _), _| (identity, name) != (&of.0, &of.1));
        }
        Ok(())
    }

    pub fn take_back_message(&self) -> Result<(), Error> {
        let Some(before) = lock(&self.before_message)?.take() else {
            return Ok(());
        };
        let mut cache = lock(&self.session_cache)?;
        for (key, record) in before.sessions {
            match record {
                Some(record) => cache.insert(key, record),
                None => cache.remove(&key),
            };
        }
        *lock(&self.used_keys)? = before.used_keys;
        *lock(&self.new_sender_keys)? = before.new_sender_keys;
        Ok(())
    }
}
