#![cfg(feature = "pddb-backend")]

use std::io::Read;
use std::sync::{Arc, Mutex};

use xous_pddb_ipc::api::VPAGE_SIZE;
use xous_pddb_ipc::{ErrorKind as IpcErrorKind, KeyHandle, OpenOptions, PddbClient};

use crate::write_record::write_record;
use crate::{Error, KvBackend};

#[derive(Debug)]
pub struct PddbBackend {
    client: Arc<Mutex<PddbClient>>,
}

impl PddbBackend {
    pub fn connect() -> Result<Self, Error> {
        PddbClient::new()
            .map(|c| PddbBackend { client: Arc::new(Mutex::new(c)) })
            .map_err(|e| Error::backend(format!("PDDB connect: {}", e)))
    }

    #[allow(dead_code)]
    pub fn is_mounted(&self) -> bool {
        match self.client.lock() {
            Ok(g) => g.is_mounted(),
            Err(_) => false,
        }
    }

    #[allow(dead_code)]
    pub fn try_mount(&self) -> Result<bool, Error> {
        let guard = self.lock()?;
        guard.try_mount().map_err(|e| map_ipc_err(e, "try_mount"))
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, PddbClient>, Error> {
        self.client.lock().map_err(|_| Error::backend("PDDB client mutex poisoned"))
    }
}

impl KvBackend for PddbBackend {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, Error> {
        let _perf_start = std::time::Instant::now();
        let guard = self.lock()?;
        let mut handle = match guard.open(dict, key, OpenOptions::default()) {
            Ok(h) => h,
            Err(e) if e.kind == IpcErrorKind::NotFound => {
                tracing::info!(
                    "perf/store: PddbBackend::get NotFound dict={:?} key={:?} ms={}",
                    dict,
                    crate::redact::log_id(key),
                    _perf_start.elapsed().as_millis()
                );
                return Ok(None);
            }
            Err(e) => return Err(map_ipc_err(e, "open for read")),
        };
        let mut bytes = Vec::new();
        read_all(&mut handle, &mut bytes).map_err(|e| match e.kind() {
            std::io::ErrorKind::InvalidData => Error::Unreadable(e.to_string()),
            _ => Error::backend(format!("read: {}", e)),
        })?;
        tracing::info!(
            "perf/store: PddbBackend::get Ok dict={:?} key={:?} len={} ms={}",
            dict,
            crate::redact::log_id(key),
            bytes.len(),
            _perf_start.elapsed().as_millis()
        );
        Ok(Some(bytes))
    }

    fn get_tail(&self, dict: &str, key: &str, len: usize) -> Result<Option<Vec<u8>>, Error> {
        let guard = self.lock()?;
        let mut handle = match guard.open(dict, key, OpenOptions::default()) {
            Ok(h) => h,
            Err(e) if e.kind == IpcErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(map_ipc_err(e, "open for tail")),
        };
        handle.skip_to_last(len as u64).map_err(|e| map_ipc_err(e, "stored length"))?;
        let mut bytes = Vec::new();
        read_all(&mut handle, &mut bytes).map_err(|e| Error::backend(format!("read tail: {}", e)))?;
        Ok(Some(bytes))
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> {
        let _perf_start = std::time::Instant::now();
        let _perf_val_len = value.len();
        let guard = self.lock()?;
        let stored = match guard.open(dict, key, OpenOptions::default()) {
            Ok(old) => {
                let (len, reserved) = old.len_and_reserved().map_err(|e| map_ipc_err(e, "stored length"))?;
                Some((old, len, reserved))
            }
            Err(e) if e.kind == IpcErrorKind::NotFound => None,
            Err(e) => return Err(map_ipc_err(e, "open for overwrite")),
        };
        let exists = stored.is_some();
        let create = || {
            if exists {
                match guard.delete_key(dict, key) {
                    Ok(()) => {}
                    Err(e) if e.kind == IpcErrorKind::NotFound => {}
                    Err(e) => return Err(map_ipc_err(e, "put: pre-delete")),
                }
            }
            guard.open(dict, key, OpenOptions::create_all()).map_err(|e| map_ipc_err(e, "open for write"))
        };
        write_record(stored, VPAGE_SIZE as u64, create, value)?;
        tracing::info!(
            "perf/store: PddbBackend::put dict={:?} key={:?} len={} ms={}",
            dict,
            crate::redact::log_id(key),
            _perf_val_len,
            _perf_start.elapsed().as_millis()
        );
        Ok(())
    }

    fn delete(&self, dict: &str, key: &str) -> Result<(), Error> {
        let _perf_start = std::time::Instant::now();
        let guard = self.lock()?;
        let result = match guard.delete_key(dict, key) {
            Ok(()) => Ok(()),
            Err(e) if e.kind == IpcErrorKind::NotFound => Ok(()),
            Err(e) => Err(map_ipc_err(e, "delete_key")),
        };
        tracing::info!(
            "perf/store: PddbBackend::delete dict={:?} key={:?} ms={}",
            dict,
            crate::redact::log_id(key),
            _perf_start.elapsed().as_millis()
        );
        result
    }

    fn delete_dict(&self, dict: &str) -> Result<(), Error> {
        let _perf_start = std::time::Instant::now();
        let guard = self.lock()?;
        let result = guard.delete_dict(dict).map_err(|e| map_ipc_err(e, "delete_dict"));
        tracing::info!(
            "perf/store: PddbBackend::delete_dict dict={:?} ms={}",
            dict,
            _perf_start.elapsed().as_millis()
        );
        result
    }

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, Error> {
        let _perf_start = std::time::Instant::now();
        let guard = self.lock()?;
        let result = match guard.list_keys(dict) {
            Ok(v) => Ok(v),
            Err(e) if e.kind == IpcErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(map_ipc_err(e, "list_keys")),
        };
        let _perf_n = result.as_ref().map(|v| v.len()).unwrap_or(0);
        tracing::info!(
            "perf/store: PddbBackend::list_keys dict={:?} n={} ms={}",
            dict,
            _perf_n,
            _perf_start.elapsed().as_millis()
        );
        result
    }
}

fn read_all(handle: &mut KeyHandle<'_>, out: &mut Vec<u8>) -> std::io::Result<()> {
    let mut chunk = [0u8; 4096];
    loop {
        let n = handle.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        out.extend_from_slice(&chunk[..n]);
    }
}

fn map_ipc_err(e: xous_pddb_ipc::Error, ctx: &str) -> Error {
    match e.kind {
        IpcErrorKind::AccessDenied => Error::backend(format!("{}: access denied", ctx)),
        IpcErrorKind::NoFreeSpace => Error::backend(format!("{}: out of space", ctx)),
        IpcErrorKind::InvalidInput => Error::backend(format!("{}: invalid input ({})", ctx, e.msg)),
        IpcErrorKind::NotFound => Error::backend(format!("{}: not found", ctx)),
        IpcErrorKind::NotMounted | IpcErrorKind::Internal | IpcErrorKind::Ipc => {
            Error::backend(format!("{}: {}", ctx, e.msg))
        }
    }
}
