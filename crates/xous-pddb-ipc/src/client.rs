use std::io::{self, Read, Write};

use num_traits::ToPrimitive;
use xous::{CID, Message, send_message};
use xous_ipc::Buffer;

use crate::api::{
    ApiToken, DICT_NAME_LEN, Error, ErrorKind, KEY_NAME_LEN, MAX_PDDBKLISTLEN, Opcode, PddbBuf,
    PddbDictRequest, PddbKeyAttrIpc, PddbKeyList, PddbKeyRequest, PddbRequestCode, PddbRetcode,
    SERVER_NAME_PDDB, SERVER_NAME_PDDB_POLLER, VPAGE_SIZE,
};
use crate::api::{PddbBasisList, SYSTEM_BASIS};

#[derive(Debug)]
pub struct PddbClient {
    main_conn: CID,
    poller_conn: CID,
}

impl PddbClient {
    pub fn new() -> Result<Self, Error> {
        let xns = xous_names::XousNames::new()
            .map_err(|e| Error::new(ErrorKind::Ipc, format!("XousNames::new failed: {:?}", e)))?;
        let main_conn = xns
            .request_connection_blocking(SERVER_NAME_PDDB)
            .map_err(|e| Error::new(ErrorKind::Ipc, format!("connect to PDDB main server: {:?}", e)))?;
        let poller_conn = xns
            .request_connection_blocking(SERVER_NAME_PDDB_POLLER)
            .map_err(|e| Error::new(ErrorKind::Ipc, format!("connect to PDDB mount poller: {:?}", e)))?;
        Ok(Self { main_conn, poller_conn })
    }

    pub fn is_mounted(&self) -> bool {
        match send_message(self.poller_conn, Message::new_blocking_scalar(0, 0, 0, 0, 0)) {
            Ok(xous::Result::Scalar1(v)) => v != 0,
            _ => false,
        }
    }

    pub fn try_mount(&self) -> Result<bool, Error> {
        let resp = send_message(
            self.main_conn,
            Message::new_blocking_scalar(Opcode::TryMount.to_usize().unwrap(), 0, 0, 0, 0),
        )
        .map_err(|e| Error::new(ErrorKind::Ipc, format!("TryMount: {:?}", e)))?;
        match resp {
            xous::Result::Scalar2(retcode, _) => Ok(retcode == 0),
            xous::Result::Scalar1(retcode) => Ok(retcode == 0),
            other => Err(Error::new(ErrorKind::Ipc, format!("TryMount: {:?}", other))),
        }
    }

    pub fn open(&self, dict: &str, key: &str, opts: OpenOptions) -> Result<KeyHandle<'_>, Error> {
        if dict.len() > DICT_NAME_LEN - 1 {
            return Err(Error::new(ErrorKind::InvalidInput, "dictionary name too long"));
        }
        if key.len() > KEY_NAME_LEN - 1 {
            return Err(Error::new(ErrorKind::InvalidInput, "key name too long"));
        }

        let request = key_request(dict, key, opts);
        let mut buf =
            Buffer::into_buf(request).map_err(|_| Error::new(ErrorKind::Ipc, "Buffer::into_buf"))?;
        buf.lend_mut(self.main_conn, Opcode::KeyRequest.to_u32().unwrap())
            .map_err(|_| Error::new(ErrorKind::Ipc, "lend_mut KeyRequest"))?;
        let response: PddbKeyRequest = buf
            .to_original::<PddbKeyRequest, _>()
            .map_err(|_| Error::new(ErrorKind::Ipc, "to_original KeyRequest"))?;

        match response.result {
            PddbRequestCode::NoErr => {
                let token = response
                    .token
                    .ok_or_else(|| Error::new(ErrorKind::Internal, "server returned no token"))?;
                Ok(KeyHandle {
                    conn: self.main_conn,
                    token,
                    pos: 0,
                    buf: Buffer::new(core::mem::size_of::<PddbBuf>()),
                })
            }
            PddbRequestCode::AccessDenied => {
                Err(Error::new(ErrorKind::AccessDenied, "dict/key access denied"))
            }
            PddbRequestCode::NotMounted => Err(Error::new(ErrorKind::NotMounted, "PDDB not mounted")),
            PddbRequestCode::NoFreeSpace => Err(Error::new(ErrorKind::NoFreeSpace, "out of space")),
            PddbRequestCode::NotFound => Err(self.not_found("dict/key not found")),
            other => Err(Error::new(ErrorKind::Internal, format!("KeyRequest: {:?}", other))),
        }
    }

    pub fn delete_key(&self, dict: &str, key: &str) -> Result<(), Error> {
        let request = key_request(dict, key, OpenOptions::default());
        let mut buf =
            Buffer::into_buf(request).map_err(|_| Error::new(ErrorKind::Ipc, "Buffer::into_buf"))?;
        buf.lend_mut(self.main_conn, Opcode::DeleteKey.to_u32().unwrap())
            .map_err(|_| Error::new(ErrorKind::Ipc, "lend_mut DeleteKey"))?;
        let response: PddbKeyRequest = buf
            .to_original::<PddbKeyRequest, _>()
            .map_err(|_| Error::new(ErrorKind::Ipc, "to_original DeleteKey"))?;
        match response.result {
            PddbRequestCode::NoErr => Ok(()),
            PddbRequestCode::NotFound => Err(self.not_found("key not found")),
            PddbRequestCode::NotMounted => Err(Error::new(ErrorKind::NotMounted, "PDDB not mounted")),
            other => Err(Error::new(ErrorKind::Internal, format!("DeleteKey: {:?}", other))),
        }
    }

    pub fn delete_dict(&self, dict: &str) -> Result<(), Error> {
        let request = key_request(dict, "", OpenOptions::default());
        let mut buf =
            Buffer::into_buf(request).map_err(|_| Error::new(ErrorKind::Ipc, "Buffer::into_buf"))?;
        buf.lend_mut(self.main_conn, Opcode::DeleteDict.to_u32().unwrap())
            .map_err(|_| Error::new(ErrorKind::Ipc, "lend_mut DeleteDict"))?;
        let response: PddbKeyRequest = buf
            .to_original::<PddbKeyRequest, _>()
            .map_err(|_| Error::new(ErrorKind::Ipc, "to_original DeleteDict"))?;
        match response.result {
            PddbRequestCode::NoErr => Ok(()),
            PddbRequestCode::NotFound => match self.not_found("dictionary not found") {
                e if e.kind == ErrorKind::NotFound => Ok(()),
                e => Err(e),
            },
            PddbRequestCode::NotMounted => Err(Error::new(ErrorKind::NotMounted, "PDDB not mounted")),
            other => Err(Error::new(ErrorKind::Internal, format!("DeleteDict: {:?}", other))),
        }
    }

    pub fn list_keys(&self, dict: &str) -> Result<Vec<String>, Error> {
        if dict.len() > DICT_NAME_LEN - 1 {
            return Err(Error::new(ErrorKind::InvalidInput, "dict name too long"));
        }

        let token = random_token_4();
        let resp = self.dict_request_send(dict_request(dict, token), Opcode::KeyCountInDict)?;
        match resp.code {
            PddbRequestCode::NoErr => {}
            PddbRequestCode::NotFound => {
                return Err(self.not_found("dictionary not found"));
            }
            PddbRequestCode::NotMounted => {
                return Err(Error::new(ErrorKind::NotMounted, "PDDB not mounted"));
            }
            other => {
                return Err(Error::new(ErrorKind::Internal, format!("KeyCountInDict: {:?}", other)));
            }
        }

        let mut keys = Vec::new();
        loop {
            let req = PddbKeyList {
                token,
                end: false,
                retcode: PddbRetcode::Uninit,
                data: [0u8; MAX_PDDBKLISTLEN],
            };
            let mut buf =
                Buffer::into_buf(req).map_err(|_| Error::new(ErrorKind::Ipc, "Buffer::into_buf KeyList"))?;
            buf.lend_mut(self.main_conn, Opcode::ListKeyV2.to_u32().unwrap())
                .map_err(|_| Error::new(ErrorKind::Ipc, "lend_mut ListKeyV2"))?;
            let response: PddbKeyList = buf
                .to_original::<PddbKeyList, _>()
                .map_err(|_| Error::new(ErrorKind::Ipc, "to_original KeyList"))?;

            match response.retcode {
                PddbRetcode::Ok => {}
                PddbRetcode::AccessDenied => {
                    return Err(Error::new(ErrorKind::AccessDenied, "key list locked by another process"));
                }
                other => {
                    return Err(Error::new(ErrorKind::Internal, format!("ListKeyV2: {:?}", other)));
                }
            }

            let mut idx = 0;
            while idx < MAX_PDDBKLISTLEN && response.data[idx] != 0 {
                let strlen = response.data[idx] as usize;
                idx += 1;
                if idx + strlen > MAX_PDDBKLISTLEN {
                    return Err(Error::new(ErrorKind::Internal, "key list overran buffer"));
                }
                let name = std::str::from_utf8(&response.data[idx..idx + strlen])
                    .map_err(|_| Error::new(ErrorKind::Internal, "key name not utf-8"))?;
                keys.push(name.to_string());
                idx += strlen;
            }

            if response.end {
                break;
            }
        }

        Ok(keys)
    }

    fn not_found(&self, what: &str) -> Error {
        match self.open_bases() {
            Ok(open) => absent_or_locked(&open, what),
            Err(e) => e,
        }
    }

    fn open_bases(&self) -> Result<Vec<String>, Error> {
        let list = PddbBasisList { list: std::array::from_fn(|_| String::new()), num: 0 };
        let mut buf = Buffer::into_buf(list).map_err(|e| ipc_err(format!("Buffer::into_buf: {:?}", e)))?;
        buf.lend_mut(self.main_conn, Opcode::ListBasis.to_u32().unwrap())
            .map_err(|e| ipc_err(format!("lend_mut ListBasis: {:?}", e)))?;
        let list = buf
            .to_original::<PddbBasisList, _>()
            .map_err(|e| ipc_err(format!("to_original ListBasis: {:?}", e)))?;
        Ok(list.list.into_iter().take(list.num as usize).collect())
    }

    fn dict_request_send(&self, request: PddbDictRequest, op: Opcode) -> Result<PddbDictRequest, Error> {
        let mut buf =
            Buffer::into_buf(request).map_err(|_| Error::new(ErrorKind::Ipc, "Buffer::into_buf"))?;
        buf.lend_mut(self.main_conn, op.to_u32().unwrap())
            .map_err(|_| Error::new(ErrorKind::Ipc, format!("lend_mut {:?}", op)))?;
        buf.to_original::<PddbDictRequest, _>()
            .map_err(|_| Error::new(ErrorKind::Ipc, "to_original DictRequest"))
    }
}

impl Drop for PddbClient {
    fn drop(&mut self) {
        // SAFETY: `xous::disconnect` is unsafe because it makes the
        // CID invalid for any concurrent users. Here, `&mut self`
        // gives exclusive access to both CIDs (no other handle can
        // call into them after Drop begins) and the function returns
        // immediately after — no later code in this Drop touches
        // either CID.
        unsafe {
            let _ = xous::disconnect(self.main_conn);
            let _ = xous::disconnect(self.poller_conn);
        }
    }
}

#[derive(Default, Clone, Copy)]
pub struct OpenOptions {
    pub create_dict: bool,
    pub create_key: bool,
    pub alloc_hint: Option<usize>,
}

impl OpenOptions {
    pub fn create_all() -> Self { Self { create_dict: true, create_key: true, alloc_hint: None } }
}

pub struct KeyHandle<'a> {
    conn: CID,
    token: ApiToken,
    pos: u64,
    buf: Buffer<'a>,
}

impl KeyHandle<'_> {
    pub fn len_and_reserved(&self) -> Result<(u64, u64), Error> {
        let request = PddbKeyAttrIpc {
            len: 0,
            reserved: 0,
            age: 0,
            dict: String::new(),
            basis: String::new(),
            flags: 0,
            index: 0,
            token: self.token,
            code: PddbRequestCode::Uninit,
        };
        let mut buf = Buffer::into_buf(request).map_err(|e| ipc_err(format!("Buffer::into_buf: {:?}", e)))?;
        buf.lend_mut(self.conn, Opcode::KeyAttributes.to_u32().unwrap())
            .map_err(|e| ipc_err(format!("lend_mut KeyAttributes: {:?}", e)))?;
        let response = buf
            .to_original::<PddbKeyAttrIpc, _>()
            .map_err(|e| ipc_err(format!("to_original KeyAttributes: {:?}", e)))?;
        match response.code {
            PddbRequestCode::NoErr => Ok((response.len, response.reserved)),
            other => Err(Error::new(ErrorKind::Internal, format!("KeyAttributes: {:?}", other))),
        }
    }
}

impl<'a> Read for KeyHandle<'a> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let readlen = {
            let pbuf = PddbBuf::from_slice_mut(self.buf.as_mut());
            pbuf.token = self.token;
            let n = buf.len().min(VPAGE_SIZE);
            pbuf.len = n as u16;
            pbuf.retcode = PddbRetcode::Uninit;
            pbuf.position = self.pos;
            n
        };
        self.buf
            .lend_mut(self.conn, Opcode::ReadKey.to_u32().unwrap())
            .map_err(|_| io::Error::other("lend_mut ReadKey"))?;
        let pbuf = PddbBuf::from_slice_mut(self.buf.as_mut());
        match pbuf.retcode {
            PddbRetcode::Ok => {
                let got = pbuf.len as usize;
                if got > readlen {
                    return Err(io::Error::other("server returned more data than requested"));
                }
                buf[..got].copy_from_slice(&pbuf.data[..got]);
                self.pos += got as u64;
                Ok(got)
            }
            PddbRetcode::UnexpectedEof => Ok(0),
            PddbRetcode::BasisLost => Err(io::Error::new(io::ErrorKind::BrokenPipe, "basis lost")),
            PddbRetcode::AccessDenied => {
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "access denied"))
            }
            PddbRetcode::InternalError => {
                Err(io::Error::new(io::ErrorKind::InvalidData, "the stored data is damaged"))
            }
            other => Err(io::Error::other(format!("ReadKey retcode {:?}", other))),
        }
    }
}

impl<'a> Write for KeyHandle<'a> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let writelen = {
            let pbuf = PddbBuf::from_slice_mut(self.buf.as_mut());
            pbuf.token = self.token;
            let n = buf.len().min(VPAGE_SIZE);
            pbuf.data[..n].copy_from_slice(&buf[..n]);
            pbuf.len = n as u16;
            pbuf.retcode = PddbRetcode::Uninit;
            pbuf.position = self.pos;
            n
        };
        self.buf
            .lend_mut(self.conn, Opcode::WriteKey.to_u32().unwrap())
            .map_err(|_| io::Error::other("lend_mut WriteKey"))?;
        let pbuf = PddbBuf::from_slice_mut(self.buf.as_mut());
        match pbuf.retcode {
            PddbRetcode::Ok => {
                let wrote = pbuf.len as usize;
                if wrote > writelen {
                    return Err(io::Error::other("server reported writing more than supplied"));
                }
                self.pos += wrote as u64;
                Ok(wrote)
            }
            PddbRetcode::DiskFull => Err(io::Error::new(io::ErrorKind::OutOfMemory, "disk full")),
            PddbRetcode::BasisLost => Err(io::Error::new(io::ErrorKind::BrokenPipe, "basis lost")),
            PddbRetcode::AccessDenied => {
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "access denied"))
            }
            other => Err(io::Error::other(format!("WriteKey retcode {:?}", other))),
        }
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

impl<'a> Drop for KeyHandle<'a> {
    fn drop(&mut self) {
        let _ = send_message(
            self.conn,
            Message::new_blocking_scalar(
                Opcode::KeyDrop.to_usize().unwrap(),
                self.token[0] as usize,
                self.token[1] as usize,
                self.token[2] as usize,
                0,
            ),
        );
    }
}

fn ipc_err(msg: impl Into<String>) -> Error { Error::new(ErrorKind::Ipc, msg) }

fn absent_or_locked(open: &[String], what: &str) -> Error {
    if open.iter().any(|b| b == SYSTEM_BASIS) {
        Error::new(ErrorKind::NotFound, what)
    } else {
        Error::new(ErrorKind::NotMounted, "the system basis is locked")
    }
}

fn random_token_4() -> [u32; 4] { xous::create_server_id().expect("create_server_id").to_array() }

fn key_request(dict: &str, key: &str, opts: OpenOptions) -> PddbKeyRequest {
    PddbKeyRequest {
        basis_specified: true,
        basis: SYSTEM_BASIS.to_string(),
        dict: dict.to_string(),
        key: key.to_string(),
        token: None,
        create_dict: opts.create_dict,
        create_key: opts.create_key,
        alloc_hint: opts.alloc_hint.map(|h| h as u64),
        cb_sid: None,
        result: PddbRequestCode::Uninit,
    }
}

fn dict_request(dict: &str, token: [u32; 4]) -> PddbDictRequest {
    PddbDictRequest {
        basis_specified: true,
        basis: SYSTEM_BASIS.to_string(),
        dict: dict.to_string(),
        key: String::new(),
        index: 0,
        token,
        code: PddbRequestCode::Uninit,
        bulk_limit: None,
        key_count: 0,
        found_key_count: 0,
    }
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc::{Sender, channel};

    use super::*;

    #[test]
    fn every_request_names_the_system_basis() {
        for (request, key, creates) in [
            (key_request("signal.state", "registration", OpenOptions::default()), "registration", false),
            (key_request("signal.state", "registration", OpenOptions::create_all()), "registration", true),
            (key_request("signal.state", "", OpenOptions::default()), "", false),
        ] {
            assert!(request.basis_specified);
            assert_eq!(request.basis, SYSTEM_BASIS);
            assert_eq!((request.dict.as_str(), request.key.as_str()), ("signal.state", key));
            assert_eq!((request.create_dict, request.create_key), (creates, creates));
        }
        let request = dict_request("signal.state", [1, 2, 3, 4]);
        assert!(request.basis_specified);
        assert_eq!(request.basis, SYSTEM_BASIS);
        assert_eq!((request.dict.as_str(), request.token), ("signal.state", [1, 2, 3, 4]));
    }

    #[repr(C, align(4096))]
    struct Page([u8; 4096]);

    fn byte_at(position: usize) -> u8 { (position % 251) as u8 }

    // Stands in for the kernel and the PDDB. The first word of a token is the length of its record.
    fn serve(mut client: TcpStream, requests: Sender<(ApiToken, usize, usize)>) -> io::Result<()> {
        client.read_exact(&mut [0; 16])?;
        client.write_all(&[1])?;
        loop {
            let mut call = [0; 9];
            for word in &mut call {
                let mut bytes = [0; size_of::<usize>()];
                client.read_exact(&mut bytes)?;
                *word = usize::from_le_bytes(bytes);
            }
            let [thread, _, _, _, opcode, ..] = call;
            let mut page = Page([0; 4096]);
            let is_read = Some(opcode) == Opcode::ReadKey.to_usize();
            let result = if is_read {
                client.read_exact(&mut page.0)?;
                let pbuf = PddbBuf::from_slice_mut(&mut page.0);
                let (start, asked) = (pbuf.position as usize, pbuf.len as usize);
                let _ = requests.send((pbuf.token, start, asked));
                let left = (pbuf.token[0] as usize).saturating_sub(start);
                let got = asked.min(left).min(pbuf.data.len());
                for (i, byte) in pbuf.data[..got].iter_mut().enumerate() {
                    *byte = byte_at(start + i);
                }
                pbuf.len = got as u16;
                pbuf.retcode = PddbRetcode::Ok;
                xous::Result::MemoryReturned(None, None)
            } else {
                xous::Result::Scalar1(0)
            };
            let mut answer = thread.to_le_bytes().to_vec();
            answer.extend(result.to_args().iter().flat_map(|word| word.to_le_bytes()));
            if is_read {
                answer.extend_from_slice(&page.0);
            }
            client.write_all(&answer)?;
        }
    }

    #[test]
    fn a_record_is_read_whole_with_one_request_for_each_page() {
        const PAGE: usize = 4064;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        // SAFETY: no other test of this crate reads or writes the environment.
        unsafe {
            std::env::set_var("XOUS_SERVER", listener.local_addr().unwrap().to_string());
            std::env::set_var("XOUS_PID", "1");
            std::env::set_var("XOUS_PROCESS_KEY", "01".repeat(16));
        }
        xous::arch::set_thread_id(1);
        let (sender, requests) = channel();
        std::thread::spawn(move || serve(listener.accept()?.0, sender));

        for len in [1, PAGE - 1, PAGE, PAGE + 1, 4072, 4073, 2 * PAGE, 2 * PAGE + 1, 3 * PAGE, 17000] {
            let token = [len as u32, 2, 3];
            let mut page = Page([0; 4096]);
            // SAFETY: the page is aligned and outlives the handle, and such a buffer does not free it.
            let buf = unsafe { Buffer::from_raw_parts(page.0.as_mut_ptr() as usize, 4096, 0) };
            let mut handle = KeyHandle { conn: 1, token, pos: 0, buf };
            let mut record = Vec::new();
            let mut chunk = [0; 4096];
            let pages = len.div_ceil(PAGE);
            for _ in 0..pages {
                let got = handle.read(&mut chunk).unwrap();
                record.extend_from_slice(&chunk[..got]);
            }
            assert_eq!(handle.read(&mut chunk).unwrap(), 0, "record of {len} bytes");
            assert!(record.iter().copied().eq((0..len).map(byte_at)), "record of {len} bytes");
            let sent: Vec<_> = requests.try_iter().collect();
            let mut expected: Vec<_> = (0..pages).map(|i| (token, i * PAGE, PAGE)).collect();
            expected.push((token, len, PAGE));
            assert_eq!(sent, expected);
        }
    }

    #[test]
    fn a_record_is_absent_only_while_the_system_basis_is_open() {
        let kind = |open: &[&str]| {
            let open: Vec<String> = open.iter().map(|b| b.to_string()).collect();
            absent_or_locked(&open, "key not found").kind
        };
        assert_eq!(kind(&[SYSTEM_BASIS]), ErrorKind::NotFound);
        assert_eq!(kind(&["second", SYSTEM_BASIS]), ErrorKind::NotFound);
        assert_eq!(kind(&["second"]), ErrorKind::NotMounted);
        assert_eq!(kind(&[]), ErrorKind::NotMounted);
    }
}
