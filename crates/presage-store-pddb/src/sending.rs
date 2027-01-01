use std::sync::atomic::{AtomicBool, Ordering};

use crate::protocol::sender_key_store::is_key_of;
use crate::protocol::session_store::SessionKey;
use crate::{Error, PddbStore};

pub struct Sending<'a>(&'a AtomicBool);

impl Drop for Sending<'_> {
    fn drop(&mut self) { self.0.store(false, Ordering::Relaxed); }
}

impl PddbStore {
    #[must_use]
    pub fn sending(&self) -> Sending<'_> {
        self.sending.store(true, Ordering::Relaxed);
        Sending(&self.sending)
    }

    pub(crate) fn write_sessions_before_sending(&self, to: &SessionKey) -> Result<(), Error> {
        if let Err(e) = self.write_sender_keys(|identity, key| identity == to.0 && is_key_of(&to.1, key)) {
            tracing::warn!("a group key is not stored: {e}");
        }
        self.write_sessions(|(identity, name, _)| (identity, name) == (&to.0, &to.1))?;
        self.keep_sessions(to)
    }
}
