use crate::{Error, KvBackend};

#[derive(Debug)]
pub struct NoBackend;

fn unreachable<T>() -> Result<T, Error> { Err(Error::backend("the PDDB cannot be reached")) }

impl KvBackend for NoBackend {
    fn get(&self, _: &str, _: &str) -> Result<Option<Vec<u8>>, Error> { unreachable() }

    fn put(&self, _: &str, _: &str, _: &[u8]) -> Result<(), Error> { unreachable() }

    fn delete(&self, _: &str, _: &str) -> Result<(), Error> { unreachable() }

    fn delete_dict(&self, _: &str) -> Result<(), Error> { unreachable() }

    fn list_keys(&self, _: &str) -> Result<Vec<String>, Error> { unreachable() }
}
