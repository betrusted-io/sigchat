use std::fmt;
use std::sync::MutexGuard;

use presage::libsignal_service::protocol::SignalProtocolError;
use serde::{Deserialize, Serialize};
use used_keys::UsedKeys;

use crate::PddbStore;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum IdentityType {
    Aci,
    Pni,
}

impl IdentityType {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            IdentityType::Aci => "aci",
            IdentityType::Pni => "pni",
        }
    }
}

impl fmt::Display for IdentityType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
}

#[derive(Clone, Debug)]
pub struct PddbProtocolStore {
    pub(crate) store: PddbStore,
    pub(crate) identity: IdentityType,
}

impl PddbProtocolStore {
    pub(crate) fn new(store: PddbStore, identity: IdentityType) -> Self { Self { store, identity } }

    fn used_keys(&self) -> Result<MutexGuard<'_, UsedKeys>, SignalProtocolError> {
        self.store
            .used_keys
            .lock()
            .map_err(|_| SignalProtocolError::InvalidState("used keys", "poisoned".into()))
    }
}

pub(crate) fn dict_session(identity: IdentityType) -> String {
    format!("signal.protocol.{}.session", identity.as_str())
}

pub(crate) fn dict_identity(identity: IdentityType) -> String {
    format!("signal.protocol.{}.identity", identity.as_str())
}

pub(crate) fn dict_prekey_bundle(identity: IdentityType) -> String {
    format!("signal.protocol.{}.prekey_bundle", identity.as_str())
}

pub(crate) fn dict_signed_prekey(identity: IdentityType) -> String {
    format!("signal.protocol.{}.signed_prekey", identity.as_str())
}

pub(crate) fn dict_kyber_prekey(identity: IdentityType) -> String {
    format!("signal.protocol.{}.kyber_prekey", identity.as_str())
}

pub(crate) fn dict_kyber_meta(identity: IdentityType) -> String {
    format!("signal.protocol.{}.kyber_meta", identity.as_str())
}

pub(crate) fn dict_sender_key(identity: IdentityType) -> String {
    format!("signal.protocol.{}.sender_key", identity.as_str())
}

pub(crate) const PREKEY_BUNDLE_KEY: &str = "all";

mod identity_key_store;
mod kyber_pre_key_store;
mod kyber_pre_key_store_ext;
mod pre_key_store;
mod pre_keys_store;
pub(crate) mod sender_key_store;
pub(crate) mod session_store;
mod session_store_ext;
mod signed_pre_key_store;
pub(crate) mod used_keys;

impl presage::libsignal_service::protocol::ProtocolStore for PddbProtocolStore {}

const BACKEND_FAILED: &str = "kv backend";

pub(crate) fn protocol_backend_err(
    e: crate::Error,
) -> presage::libsignal_service::protocol::SignalProtocolError {
    presage::libsignal_service::protocol::SignalProtocolError::InvalidState(BACKEND_FAILED, e.to_string())
}

pub fn is_backend_error(error: &SignalProtocolError) -> bool {
    matches!(error, SignalProtocolError::InvalidState(BACKEND_FAILED, _))
}

pub(crate) fn backend_get_json_protocol<T: for<'de> serde::Deserialize<'de>>(
    backend: &dyn crate::KvBackend,
    dict: &str,
    key: &str,
) -> Result<Option<T>, presage::libsignal_service::protocol::SignalProtocolError> {
    crate::get_or_absent(backend, dict, key, |bytes| serde_json::from_slice(bytes))
        .map_err(protocol_backend_err)
}

pub(crate) fn backend_put_json_protocol<T: serde::Serialize + ?Sized>(
    backend: &dyn crate::KvBackend,
    dict: &str,
    key: &str,
    value: &T,
    encode_context: &'static str,
) -> Result<(), presage::libsignal_service::protocol::SignalProtocolError> {
    use presage::libsignal_service::protocol::SignalProtocolError;
    let bytes = serde_json::to_vec(value)
        .map_err(|e| SignalProtocolError::InvalidState(encode_context, e.to_string()))?;
    backend.put(dict, key, &bytes).map_err(protocol_backend_err)
}
