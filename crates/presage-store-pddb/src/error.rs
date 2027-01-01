use presage::store::StoreError as PresageStoreError;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("kv backend: {0}")]
    Backend(String),

    #[error("unreadable record: {0}")]
    Unreadable(String),

    #[error("encode: {0}")]
    Encode(String),

    #[error("decode: {0}")]
    Decode(String),

    #[error("protocol: {0}")]
    Protocol(#[from] presage::libsignal_service::protocol::SignalProtocolError),
}

impl PresageStoreError for Error {}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self { Error::Decode(e.to_string()) }
}

impl Error {
    pub(crate) fn encode<E: std::fmt::Display>(e: E) -> Self { Error::Encode(e.to_string()) }

    pub(crate) fn backend<E: std::fmt::Display>(e: E) -> Self { Error::Backend(e.to_string()) }

    #[cfg(any(feature = "pddb-backend", test))]
    pub(crate) fn read(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::InvalidData => Error::Unreadable(e.to_string()),
            _ => Error::Backend(format!("read: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;

    #[test]
    fn only_damaged_data_is_an_unreadable_record() {
        assert!(matches!(Error::read(ErrorKind::InvalidData.into()), Error::Unreadable(_)));
        for kind in
            [ErrorKind::BrokenPipe, ErrorKind::PermissionDenied, ErrorKind::OutOfMemory, ErrorKind::Other]
        {
            assert!(matches!(Error::read(kind.into()), Error::Backend(_)), "{kind}");
        }
    }
}
