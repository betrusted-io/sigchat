use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use crate::{Error, KvBackend};

type Store = HashMap<(String, String), Vec<u8>>;

#[derive(Default, Debug)]
pub struct MockBackend {
    inner: Mutex<Store>,
}

impl MockBackend {
    pub fn new() -> Self { Self::default() }

    fn lock(&self) -> Result<MutexGuard<'_, Store>, Error> {
        self.inner.lock().map_err(|_| Error::backend("mock backend mutex poisoned"))
    }
}

impl KvBackend for MockBackend {
    fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, Error> {
        Ok(self.lock()?.get(&(dict.to_owned(), key.to_owned())).cloned())
    }

    fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> {
        self.lock()?.insert((dict.to_owned(), key.to_owned()), value.to_vec());
        Ok(())
    }

    fn delete(&self, dict: &str, key: &str) -> Result<(), Error> {
        self.lock()?.remove(&(dict.to_owned(), key.to_owned()));
        Ok(())
    }

    fn delete_dict(&self, dict: &str) -> Result<(), Error> {
        let mut guard = self.lock()?;
        guard.retain(|(d, _), _| d != dict);
        Ok(())
    }

    fn list_keys(&self, dict: &str) -> Result<Vec<String>, Error> {
        Ok(self.lock()?.keys().filter(|(d, _)| d == dict).map(|(_, k)| k.clone()).collect())
    }
}
