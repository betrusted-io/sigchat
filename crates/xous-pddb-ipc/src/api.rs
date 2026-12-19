use bitfield::bitfield;
use num_derive::{FromPrimitive, ToPrimitive};

pub const SERVER_NAME_PDDB: &str = "_Plausibly Deniable Database_";

pub const SERVER_NAME_PDDB_POLLER: &str = "_PDDB Mount Poller_";

pub const BASIS_NAME_LEN: usize = 64;

pub const DICT_NAME_LEN: usize = 127 - 4 - 4 - 4 - 4;

pub const KEY_NAME_LEN: usize = 127 - 8 - 8 - 8 - 4 - 4;

pub type ApiToken = [u32; 3];

#[derive(Debug, Clone, Copy, FromPrimitive, ToPrimitive)]
#[repr(u32)]
pub enum Opcode {
    IsMounted = 0,
    TryMount = 1,
    DeleteKey = 8,
    DeleteDict = 9,
    KeyAttributes = 10,
    KeyCountInDict = 11,
    KeyRequest = 15,
    ReadKey = 16,
    WriteKey = 17,
    WriteKeyFlush = 18,
    KeyDrop = 20,
    ListKeyV2 = 45,
    WriteKeyBatch = 57,
}

#[derive(Debug, Clone, Copy)]
#[repr(u32)]
pub enum PollOp {
    Poll = 0,
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize, Debug, Clone)]
pub enum PddbRequestCode {
    Create = 0,
    Open = 1,
    Close = 2,
    Delete = 3,
    NoErr = 4,
    NotMounted = 5,
    NoFreeSpace = 6,
    NotFound = 7,
    InternalError = 8,
    AccessDenied = 9,
    Uninit = 10,
    DuplicateEntry = 11,
    BulkRead = 12,
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum PddbRetcode {
    Uninit = 0,
    Ok = 1,
    BasisLost = 2,
    AccessDenied = 3,
    UnexpectedEof = 4,
    InternalError = 5,
    DiskFull = 6,
}

bitfield! {
    #[derive(Copy, Clone, PartialEq, Eq)]
    pub struct KeyFlags(u32);
    impl Debug;
    pub valid, set_valid: 0;
    pub unresolved, set_unresolved: 1;
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct PddbKeyRequest {
    pub basis_specified: bool,
    pub basis: String,
    pub dict: String,
    pub key: String,
    pub token: Option<ApiToken>,
    pub create_dict: bool,
    pub create_key: bool,
    pub alloc_hint: Option<u64>,
    pub cb_sid: Option<[u32; 4]>,
    pub result: PddbRequestCode,
}

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize, Clone)]
pub struct PddbDictRequest {
    pub basis_specified: bool,
    pub basis: String,
    pub dict: String,
    pub key: String,
    pub index: u32,
    pub token: [u32; 4],
    pub code: PddbRequestCode,
    pub bulk_limit: Option<usize>,
    pub key_count: u32,
    pub found_key_count: u32,
}

pub const MAX_PDDBKLISTLEN: usize = 4064;

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct PddbKeyList {
    pub token: [u32; 4],
    pub data: [u8; MAX_PDDBKLISTLEN],
    pub retcode: PddbRetcode,
    pub end: bool,
}

pub const MAX_PDDB_WRITE_BATCH_LEN: usize = 3800;

#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct PddbWriteBatch {
    pub basis_specified: bool,
    pub basis: String,
    pub data: [u8; MAX_PDDB_WRITE_BATCH_LEN],
    pub retcode: PddbRetcode,
}

pub const PDDB_BUF_DATA_LEN: usize = 4072;

#[repr(C, align(4096))]
pub struct PddbBuf {
    pub token: ApiToken,
    pub retcode: PddbRetcode,
    pub reserved: u8,
    pub len: u16,
    pub position: u64,
    pub data: [u8; PDDB_BUF_DATA_LEN],
}

impl PddbBuf {
    pub fn from_slice_mut(s: &mut [u8]) -> &mut Self {
        // SAFETY: `xous_ipc::Buffer::new(4096)` always returns a
        // page-aligned allocation of at least 4096 bytes; `Buffer::as_mut`
        // exposes that page's backing memory. The cast preserves
        // provenance and produces a single `&mut PddbBuf` whose
        // lifetime is bounded by the input slice — no aliasing.
        // Upstream PDDB uses the same pointer-only cast on the same
        // input source.
        unsafe { &mut *(s.as_mut_ptr() as *mut Self) }
    }
}

const _ASSERT_PDDB_BUF_SIZE: () = {
    if core::mem::size_of::<PddbBuf>() != 4096 {
        panic!("PddbBuf must be exactly one 4096-byte page");
    }
};

#[derive(Debug, Clone)]
pub struct Error {
    pub kind: ErrorKind,
    pub msg: String,
}

impl Error {
    pub fn new(kind: ErrorKind, msg: impl Into<String>) -> Self { Self { kind, msg: msg.into() } }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.msg)
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    NotMounted,
    NotFound,
    AccessDenied,
    InvalidInput,
    NoFreeSpace,
    Internal,
    Ipc,
}
