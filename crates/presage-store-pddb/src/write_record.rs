use std::io::Write;

use crate::Error;

pub(crate) fn write_record<H: Write>(
    stored: Option<(H, u64, u64)>,
    page: u64,
    create: impl FnOnce() -> Result<H, Error>,
    value: &[u8],
) -> Result<(), Error> {
    let new_len = value.len() as u64;
    let mut handle = match stored {
        Some((handle, len, reserved)) if page <= len && len <= new_len && new_len <= reserved => handle,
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
        reserved: Cell<usize>,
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
            if self.storage.reserved.get() < end {
                self.storage.reserved.set(end.next_multiple_of(PIECE));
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
            let stored = self
                .record
                .borrow()
                .as_ref()
                .map(|r| (Handle { storage: self, pos: 0 }, r.len() as u64, self.reserved.get() as u64));
            let create = || {
                self.creations.set(self.creations.get() + 1);
                *self.record.borrow_mut() = Some(Vec::new());
                self.reserved.set(0);
                Ok(Handle { storage: self, pos: 0 })
            };
            write_record(stored, PIECE as u64, create, value)
        }

        fn record(&self) -> Vec<u8> { self.record.borrow().clone().unwrap() }
    }

    #[test]
    fn a_record_is_created_when_absent_small_shorter_or_too_long_for_its_space() {
        let storage = Storage::default();
        for (value, creations) in [
            ("absent", 1),
            ("equals", 1),
            ("fits now", 1),
            ("too long!", 2),
            ("shorter", 3),
            ("", 4),
            ("", 5),
            ("from empty", 6),
            ("abc", 7),
            ("xyz", 8),
            ("page", 9),
            ("same", 9),
            ("page+", 10),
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
        assert_eq!(storage.creations.get(), 1);
    }

    #[test]
    fn a_failed_creation_is_reported_and_the_next_one_repairs_it() {
        let storage = Storage::default();
        assert!(storage.put(b"aaaaaaaaaa", 1).is_err());
        assert_eq!(storage.record(), b"aaaa");
        storage.put(b"bbbbbbbbbb", usize::MAX).unwrap();
        assert_eq!(storage.record(), b"bbbbbbbbbb");
        assert_eq!(storage.creations.get(), 2);
    }
}
