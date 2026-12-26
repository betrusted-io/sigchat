use std::io::Write;

use crate::Error;

pub(crate) fn write_record<H: Write>(
    stored: Option<(H, u64)>,
    create: impl FnOnce() -> Result<H, Error>,
    value: &[u8],
) -> Result<(), Error> {
    let mut handle = match stored {
        Some((handle, len)) if len <= value.len() as u64 => handle,
        stored => {
            drop(stored);
            create()?
        }
    };
    handle.write_all(value).map_err(|e| Error::backend(format!("write: {}", e)))
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::io;

    use super::*;

    const PIECE: usize = 4;

    #[derive(Default)]
    struct Storage {
        record: RefCell<Option<Vec<u8>>>,
        creations: Cell<usize>,
        pieces_left: Cell<usize>,
    }

    struct Handle<'a> {
        storage: &'a Storage,
        pos: usize,
    }

    impl Write for Handle<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.storage.pieces_left.get() == 0 {
                return Err(io::Error::other("no more pieces"));
            }
            self.storage.pieces_left.set(self.storage.pieces_left.get() - 1);
            let n = buf.len().min(PIECE);
            let mut record = self.storage.record.borrow_mut();
            let record = record.as_mut().unwrap();
            let end = self.pos + n;
            if record.len() < end {
                record.resize(end, 0);
            }
            record[self.pos..end].copy_from_slice(&buf[..n]);
            self.pos = end;
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }

    impl Storage {
        fn put(&self, value: &[u8], pieces: usize) -> Result<(), Error> {
            self.pieces_left.set(pieces);
            let stored =
                self.record.borrow().as_ref().map(|r| (Handle { storage: self, pos: 0 }, r.len() as u64));
            let create = || {
                self.creations.set(self.creations.get() + 1);
                *self.record.borrow_mut() = Some(Vec::new());
                Ok(Handle { storage: self, pos: 0 })
            };
            write_record(stored, create, value)
        }

        fn record(&self) -> Vec<u8> { self.record.borrow().clone().unwrap() }
    }

    #[test]
    fn only_an_absent_or_a_shorter_record_is_created() {
        let storage = Storage::default();
        for (value, creations) in [
            ("absent", 1),
            ("equals", 1),
            ("longer by a piece", 1),
            ("shorter", 2),
            ("", 3),
            ("", 3),
            ("from empty", 3),
        ] {
            storage.put(value.as_bytes(), usize::MAX).unwrap();
            assert_eq!(storage.record(), value.as_bytes());
            assert_eq!(storage.creations.get(), creations, "{value:?}");
        }
    }

    #[test]
    fn a_failed_overwrite_is_reported_and_the_next_one_repairs_it() {
        let storage = Storage::default();
        storage.put(b"aaaaaaaaaa", usize::MAX).unwrap();
        assert!(storage.put(b"bbbbbbbbbbbb", 1).is_err());
        assert_eq!(storage.record(), b"bbbbaaaaaa");
        storage.put(b"cccccccccccc", usize::MAX).unwrap();
        assert_eq!(storage.record(), b"cccccccccccc");
    }
}
