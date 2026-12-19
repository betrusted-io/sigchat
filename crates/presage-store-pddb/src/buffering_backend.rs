use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::{Error, KvBackend};

#[derive(Debug, Clone)]
enum BufferEntry {
    Put(Vec<u8>),
    Delete,
}

pub struct BufferingBackend {
    inner: Arc<dyn KvBackend>,
    batching: AtomicBool,
    buffer: Mutex<HashMap<(String, String), BufferEntry>>,
}

impl std::fmt::Debug for BufferingBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let buffered = self.buffer.lock().map(|b| b.len()).unwrap_or(0);
        f.debug_struct("BufferingBackend")
            .field("batching", &self.batching.load(Ordering::Acquire))
            .field("buffered_entries", &buffered)
            .finish_non_exhaustive()
    }
}

impl BufferingBackend {
    pub fn new(inner: Arc<dyn KvBackend>) -> Self {
        Self { inner, batching: AtomicBool::new(false), buffer: Mutex::new(HashMap::new()) }
    }

    pub fn is_batching(&self) -> bool { self.batching.load(Ordering::Acquire) }

    pub fn buffered_len(&self) -> usize { self.buffer.lock().map(|b| b.len()).unwrap_or(0) }

    pub fn begin_batch(&self) -> Result<BatchGuard<'_>, Error> {
        match self.batching.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {
                tracing::info!("perf/store: BufferingBackend::begin_batch opened");
                Ok(BatchGuard { backend: self, committed: false })
            }
            Err(_) => Err(Error::backend("batch already in flight on this backend")),
        }
    }

    fn commit_internal(&self) -> Result<usize, Error> {
        let _perf_start = std::time::Instant::now();
        let entries = {
            let mut guard = self.buffer.lock().map_err(|_| Error::backend("buffer mutex poisoned"))?;
            std::mem::take(&mut *guard)
        };
        let total_count = entries.len();

        let mut puts: Vec<(String, String, Vec<u8>)> = Vec::new();
        let mut deletes: Vec<(String, String)> = Vec::new();
        for ((dict, key), entry) in entries {
            match entry {
                BufferEntry::Put(bytes) => puts.push((dict, key, bytes)),
                BufferEntry::Delete => deletes.push((dict, key)),
            }
        }

        let _perf_puts = puts.len();
        let _perf_deletes = deletes.len();
        let mut first_err: Option<Error> = None;
        let mut put_batch_fell_back = false;

        if !puts.is_empty() {
            let put_views: Vec<(&str, &str, &[u8])> =
                puts.iter().map(|(d, k, v)| (d.as_str(), k.as_str(), v.as_slice())).collect();
            if let Err(batch_err) = self.inner.put_batch(&put_views) {
                put_batch_fell_back = true;
                tracing::warn!(
                    "perf/store: BufferingBackend::commit put_batch failed ({}), \
                     falling back to per-entry inner.put for {} entries",
                    batch_err,
                    puts.len()
                );
                for (dict, key, value) in &puts {
                    if let Err(e) = self.inner.put(dict, key, value) {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                    }
                }
            }
        }

        for (dict, key) in deletes {
            if let Err(e) = self.inner.delete(&dict, &key) {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }

        self.batching.store(false, Ordering::Release);
        tracing::info!(
            "perf/store: BufferingBackend::commit n_entries={} (puts={}, deletes={}) put_batch_fell_back={} ms={}",
            total_count,
            _perf_puts,
            _perf_deletes,
            put_batch_fell_back,
            _perf_start.elapsed().as_millis()
        );
        match first_err {
            None => Ok(total_count),
            Some(e) => Err(e),
        }
    }

    fn abort_internal(&self) {
        let _perf_buffered_count = self.buffer.lock().map(|g| g.len()).unwrap_or(0);
        if let Ok(mut guard) = self.buffer.lock() {
            guard.clear();
        }
        self.batching.store(false, Ordering::Release);
        tracing::info!("perf/store: BufferingBackend::abort discarded={} (no replay)", _perf_buffered_count);
    }
}

impl KvBackend for BufferingBackend {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, Error> {
        if self.is_batching() {
            if let Ok(buf) = self.buffer.lock() {
                if let Some(entry) = buf.get(&(dict.to_string(), key.to_string())) {
                    return Ok(match entry {
                        BufferEntry::Put(bytes) => Some(bytes.clone()),
                        BufferEntry::Delete => None,
                    });
                }
            }
        }
        self.inner.get(dict, key)
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> {
        if self.is_batching() {
            let mut buf = self.buffer.lock().map_err(|_| Error::backend("buffer mutex poisoned"))?;
            buf.insert((dict.to_string(), key.to_string()), BufferEntry::Put(value.to_vec()));
            Ok(())
        } else {
            self.inner.put(dict, key, value)
        }
    }

    fn delete(&self, dict: &str, key: &str) -> Result<(), Error> {
        if self.is_batching() {
            let mut buf = self.buffer.lock().map_err(|_| Error::backend("buffer mutex poisoned"))?;
            buf.insert((dict.to_string(), key.to_string()), BufferEntry::Delete);
            Ok(())
        } else {
            self.inner.delete(dict, key)
        }
    }

    fn delete_dict(&self, dict: &str) -> Result<(), Error> {
        if self.is_batching() {
            if let Ok(mut buf) = self.buffer.lock() {
                buf.retain(|(d, _), _| d != dict);
            }
        }
        self.inner.delete_dict(dict)
    }

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, Error> {
        let inner_keys = self.inner.list_keys(dict)?;
        if !self.is_batching() {
            return Ok(inner_keys);
        }
        let buf = self.buffer.lock().map_err(|_| Error::backend("buffer mutex poisoned"))?;
        let mut keys: std::collections::BTreeSet<String> = inner_keys.into_iter().collect();
        for ((d, k), entry) in buf.iter() {
            if d != dict {
                continue;
            }
            match entry {
                BufferEntry::Put(_) => {
                    keys.insert(k.clone());
                }
                BufferEntry::Delete => {
                    keys.remove(k);
                }
            }
        }
        Ok(keys.into_iter().collect())
    }
}

pub struct BatchGuard<'a> {
    backend: &'a BufferingBackend,
    committed: bool,
}

impl<'a> BatchGuard<'a> {
    pub fn commit(mut self) -> Result<usize, Error> {
        self.committed = true;
        self.backend.commit_internal()
    }

    pub fn buffered_len(&self) -> usize { self.backend.buffered_len() }
}

impl<'a> Drop for BatchGuard<'a> {
    fn drop(&mut self) {
        if !self.committed {
            self.backend.abort_internal();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MockBackend;

    fn make() -> Arc<BufferingBackend> { Arc::new(BufferingBackend::new(Arc::new(MockBackend::new()))) }

    #[test]
    fn passthrough_when_not_batching() {
        let b = make();
        b.put("d", "k", b"v").unwrap();
        assert_eq!(b.get("d", "k").unwrap().as_deref(), Some(b"v".as_slice()));
        b.delete("d", "k").unwrap();
        assert_eq!(b.get("d", "k").unwrap(), None);
    }

    #[test]
    fn batched_put_invisible_to_inner_pre_commit() {
        let b = make();
        b.put("d", "k", b"baseline").unwrap();

        let guard = b.begin_batch().unwrap();
        b.put("d", "k", b"batched").unwrap();
        assert_eq!(b.get("d", "k").unwrap().as_deref(), Some(b"batched".as_slice()));
        drop(guard);
        assert!(!b.is_batching());
        assert_eq!(b.get("d", "k").unwrap().as_deref(), Some(b"baseline".as_slice()));
    }

    #[test]
    fn commit_replays_puts() {
        let b = make();
        let guard = b.begin_batch().unwrap();
        b.put("d", "k1", b"v1").unwrap();
        b.put("d", "k2", b"v2").unwrap();
        b.put("d", "k3", b"v3").unwrap();
        assert_eq!(guard.buffered_len(), 3);
        let n = guard.commit().unwrap();
        assert_eq!(n, 3);
        assert!(!b.is_batching());
        assert_eq!(b.get("d", "k1").unwrap().as_deref(), Some(b"v1".as_slice()));
        assert_eq!(b.get("d", "k2").unwrap().as_deref(), Some(b"v2".as_slice()));
        assert_eq!(b.get("d", "k3").unwrap().as_deref(), Some(b"v3".as_slice()));
    }

    #[test]
    fn commit_replays_deletes() {
        let b = make();
        b.put("d", "k", b"baseline").unwrap();
        let guard = b.begin_batch().unwrap();
        b.delete("d", "k").unwrap();
        assert_eq!(b.get("d", "k").unwrap(), None);
        guard.commit().unwrap();
        assert_eq!(b.get("d", "k").unwrap(), None);
    }

    #[test]
    fn delete_then_put_in_same_batch() {
        let b = make();
        b.put("d", "k", b"baseline").unwrap();
        let guard = b.begin_batch().unwrap();
        b.delete("d", "k").unwrap();
        b.put("d", "k", b"replaced").unwrap();
        assert_eq!(b.get("d", "k").unwrap().as_deref(), Some(b"replaced".as_slice()));
        guard.commit().unwrap();
        assert_eq!(b.get("d", "k").unwrap().as_deref(), Some(b"replaced".as_slice()));
    }

    #[test]
    fn abort_loses_buffered_writes() {
        let b = make();
        b.put("d", "k", b"baseline").unwrap();
        {
            let _guard = b.begin_batch().unwrap();
            b.put("d", "k", b"discarded").unwrap();
            b.put("d", "fresh", b"never_committed").unwrap();
        }
        assert!(!b.is_batching());
        assert_eq!(b.get("d", "k").unwrap().as_deref(), Some(b"baseline".as_slice()));
        assert_eq!(b.get("d", "fresh").unwrap(), None);
    }

    #[test]
    fn two_batches_in_flight_refused() {
        let b = make();
        let _guard1 = b.begin_batch().unwrap();
        let r = b.begin_batch();
        assert!(r.is_err());
    }

    #[test]
    fn list_keys_overlay_during_batch() {
        let b = make();
        b.put("d", "a", b"1").unwrap();
        b.put("d", "b", b"2").unwrap();
        let guard = b.begin_batch().unwrap();
        b.delete("d", "a").unwrap();
        b.put("d", "c", b"3").unwrap();
        let mut listed = b.list_keys("d").unwrap();
        listed.sort();
        assert_eq!(listed, vec!["b".to_string(), "c".to_string()]);
        drop(guard);
        let mut listed = b.list_keys("d").unwrap();
        listed.sort();
        assert_eq!(listed, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn coalesce_same_key_overwrites() {
        let b = make();
        let guard = b.begin_batch().unwrap();
        b.put("d", "k", b"v1").unwrap();
        b.put("d", "k", b"v2").unwrap();
        b.put("d", "k", b"v3").unwrap();
        assert_eq!(guard.buffered_len(), 1);
        let n = guard.commit().unwrap();
        assert_eq!(n, 1);
        assert_eq!(b.get("d", "k").unwrap().as_deref(), Some(b"v3".as_slice()));
    }

    #[derive(Debug)]
    struct CountingBackend {
        inner: Arc<MockBackend>,
        puts: std::sync::atomic::AtomicUsize,
        batches: std::sync::atomic::AtomicUsize,
        batch_total_entries: std::sync::atomic::AtomicUsize,
        fail_batch: std::sync::atomic::AtomicBool,
    }

    impl CountingBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inner: Arc::new(MockBackend::new()),
                puts: Default::default(),
                batches: Default::default(),
                batch_total_entries: Default::default(),
                fail_batch: Default::default(),
            })
        }

        fn puts(&self) -> usize { self.puts.load(std::sync::atomic::Ordering::Acquire) }

        fn batches(&self) -> usize { self.batches.load(std::sync::atomic::Ordering::Acquire) }

        fn batch_total(&self) -> usize { self.batch_total_entries.load(std::sync::atomic::Ordering::Acquire) }

        fn set_fail_batch(&self, fail: bool) {
            self.fail_batch.store(fail, std::sync::atomic::Ordering::Release);
        }
    }

    impl KvBackend for CountingBackend {
        fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, Error> { self.inner.get(dict, key) }

        fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> {
            self.puts.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            self.inner.put(dict, key, value)
        }

        fn put_batch(&self, entries: &[(&str, &str, &[u8])]) -> Result<(), Error> {
            self.batches.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            self.batch_total_entries.fetch_add(entries.len(), std::sync::atomic::Ordering::AcqRel);
            if self.fail_batch.load(std::sync::atomic::Ordering::Acquire) {
                return Err(Error::backend("simulated batch-size overflow"));
            }
            for (d, k, v) in entries {
                self.inner.put(d, k, v)?;
            }
            Ok(())
        }

        fn delete(&self, dict: &str, key: &str) -> Result<(), Error> { self.inner.delete(dict, key) }

        fn delete_dict(&self, dict: &str) -> Result<(), Error> { self.inner.delete_dict(dict) }

        fn list_keys(&self, dict: &str) -> Result<Vec<String>, Error> { self.inner.list_keys(dict) }
    }

    #[test]
    fn commit_uses_put_batch_not_per_put_loop() {
        let counting = CountingBackend::new();
        let bb = BufferingBackend::new(counting.clone());

        let guard = bb.begin_batch().unwrap();
        bb.put("d", "k1", b"v1").unwrap();
        bb.put("d", "k2", b"v2").unwrap();
        bb.put("d", "k3", b"v3").unwrap();
        let n = guard.commit().unwrap();
        assert_eq!(n, 3);

        assert_eq!(counting.batches(), 1);
        assert_eq!(counting.batch_total(), 3);
        assert_eq!(counting.puts(), 0);
    }

    #[test]
    fn unbatched_put_uses_put_not_put_batch() {
        let counting = CountingBackend::new();
        let bb = BufferingBackend::new(counting.clone());

        bb.put("d", "k", b"v").unwrap();

        assert_eq!(counting.batches(), 0);
        assert_eq!(counting.puts(), 1);
    }

    #[test]
    fn commit_falls_back_to_per_put_when_put_batch_fails() {
        let counting = CountingBackend::new();
        counting.set_fail_batch(true);
        let bb = BufferingBackend::new(counting.clone());

        let guard = bb.begin_batch().unwrap();
        bb.put("d", "k1", b"v1").unwrap();
        bb.put("d", "k2", b"v2").unwrap();
        bb.put("d", "k3", b"v3").unwrap();
        let n = guard.commit().expect("commit must succeed via fallback");
        assert_eq!(n, 3, "commit returns total entry count even on fallback");

        assert_eq!(counting.batches(), 1);
        assert_eq!(counting.puts(), 3);
        assert_eq!(counting.inner.get("d", "k1").unwrap().as_deref(), Some(b"v1".as_slice()));
        assert_eq!(counting.inner.get("d", "k2").unwrap().as_deref(), Some(b"v2".as_slice()));
        assert_eq!(counting.inner.get("d", "k3").unwrap().as_deref(), Some(b"v3".as_slice()));
    }
}
