use std::sync::Arc;

use crate::{Error, KvBackend};

#[derive(Debug)]
pub struct SkipUnchanged {
    inner: Arc<dyn KvBackend>,
}

impl SkipUnchanged {
    pub fn new(inner: Arc<dyn KvBackend>) -> Self { Self { inner } }
}

impl KvBackend for SkipUnchanged {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, Error> { self.inner.get(dict, key) }

    fn get_tail(&self, dict: &str, key: &str, len: usize) -> Result<Option<Vec<u8>>, Error> {
        self.inner.get_tail(dict, key, len)
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> {
        match self.inner.get(dict, key) {
            Ok(Some(stored)) if stored == value => return Ok(()),
            Ok(Some(stored)) if stored.is_empty() => self.inner.delete(dict, key)?,
            _ => {}
        }
        self.inner.put(dict, key, value)
    }

    fn delete(&self, dict: &str, key: &str) -> Result<(), Error> { self.inner.delete(dict, key) }

    fn delete_dict(&self, dict: &str) -> Result<(), Error> { self.inner.delete_dict(dict) }

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, Error> { self.inner.list_keys(dict) }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;
    use crate::{BufferingBackend, MockBackend};

    #[derive(Debug, Default)]
    struct Counting {
        records: MockBackend,
        changes: AtomicUsize,
        unreadable: AtomicBool,
    }

    impl Counting {
        fn changes(&self) -> usize { self.changes.load(Ordering::Relaxed) }

        fn count(&self) { self.changes.fetch_add(1, Ordering::Relaxed); }
    }

    impl KvBackend for Counting {
        fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, Error> {
            if self.unreadable.load(Ordering::Relaxed) {
                return Err(Error::backend("unreadable"));
            }
            self.records.get(dict, key)
        }

        fn get_tail(&self, dict: &str, key: &str, len: usize) -> Result<Option<Vec<u8>>, Error> {
            self.records.get_tail(dict, key, len)
        }

        fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> {
            self.count();
            self.records.put(dict, key, value)
        }

        fn delete(&self, dict: &str, key: &str) -> Result<(), Error> {
            self.count();
            self.records.delete(dict, key)
        }

        fn delete_dict(&self, dict: &str) -> Result<(), Error> {
            self.count();
            self.records.delete_dict(dict)
        }

        fn list_keys(&self, dict: &str) -> Result<Vec<String>, Error> { self.records.list_keys(dict) }
    }

    fn make() -> (Arc<Counting>, SkipUnchanged) {
        let storage = Arc::new(Counting::default());
        (storage.clone(), SkipUnchanged::new(storage))
    }

    #[test]
    fn only_a_changed_or_absent_record_is_written() {
        let (storage, b) = make();
        b.put("d", "k", b"one").unwrap();
        assert_eq!(storage.changes(), 1);
        b.put("d", "k", b"one").unwrap();
        assert_eq!(storage.changes(), 1, "the same bytes were written again");
        b.put("d", "k", b"two").unwrap();
        assert_eq!(storage.changes(), 2);
        assert_eq!(b.get("d", "k").unwrap().as_deref(), Some(b"two".as_slice()));
        b.put("d", "empty", b"").unwrap();
        assert_eq!(storage.changes(), 3);
        assert_eq!(b.get("d", "empty").unwrap().as_deref(), Some(b"".as_slice()));
    }

    #[test]
    fn a_record_that_reads_as_empty_is_deleted_before_it_is_written() {
        let (storage, b) = make();
        storage.records.put("d", "k", b"").unwrap();
        b.put("d", "k", b"one").unwrap();
        assert_eq!(storage.changes(), 2);
        assert_eq!(b.get("d", "k").unwrap().as_deref(), Some(b"one".as_slice()));
    }

    #[test]
    fn a_failed_read_still_writes() {
        let (storage, b) = make();
        b.put("d", "k", b"one").unwrap();
        storage.unreadable.store(true, Ordering::Relaxed);
        b.put("d", "k", b"one").unwrap();
        b.put("d", "k", b"two").unwrap();
        assert_eq!(storage.changes(), 3);
        assert_eq!(storage.records.get("d", "k").unwrap().as_deref(), Some(b"two".as_slice()));
    }

    #[test]
    fn a_tail_is_read_without_the_whole_record() {
        let (storage, b) = make();
        let b = BufferingBackend::new(Arc::new(b));
        b.put("d", "k", b"record").unwrap();
        storage.unreadable.store(true, Ordering::Relaxed);
        assert!(b.get("d", "k").is_err());
        assert_eq!(b.get_tail("d", "k", 4).unwrap().as_deref(), Some(b"cord".as_slice()));
    }

    #[test]
    fn the_last_value_put_in_batches_is_stored() {
        let (storage, b) = make();
        let b = BufferingBackend::new(Arc::new(b));
        let batch = |values: &[&[u8]]| {
            let guard = b.begin_batch().unwrap();
            for value in values {
                b.put("d", "k", value).unwrap();
                assert_eq!(b.get("d", "k").unwrap().as_deref(), Some(*value));
            }
            guard.commit().unwrap();
            assert_eq!(storage.records.get("d", "k").unwrap().as_deref(), values.last().copied());
            storage.changes()
        };
        assert_eq!(batch(&[b"A"]), 1);
        assert_eq!(batch(&[b"A", b"B", b"A"]), 1);
        assert_eq!(batch(&[b"B"]), 2);
        assert_eq!(batch(&[b"A"]), 3);
    }
}
