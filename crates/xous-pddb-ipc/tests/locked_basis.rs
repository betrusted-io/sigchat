use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use xous::{SID, SysCallNumber};
use xous_ipc::Buffer;
use xous_pddb_ipc::api::{PddbBasisList, PddbDictRequest, PddbKeyRequest, PddbRequestCode};
use xous_pddb_ipc::{ErrorKind, OpenOptions, PddbClient, SYSTEM_BASIS};

const PAGE: usize = 4096;
const NAMES: usize = 1;
const PDDB: usize = 2;

const LIST_BASIS: usize = 2;
const DELETE_KEY: usize = 8;
const DELETE_DICT: usize = 9;
const KEY_COUNT_IN_DICT: usize = 11;
const KEY_REQUEST: usize = 15;

type Answers = Arc<Mutex<HashMap<usize, (Vec<u8>, usize)>>>;

fn serve(mut kernel: TcpStream, answers: Answers) -> io::Result<()> {
    kernel.read_exact(&mut [0; 16])?;
    kernel.write_all(&[1])?;
    loop {
        let mut call = [0; 9];
        for word in &mut call {
            let mut bytes = [0; size_of::<usize>()];
            kernel.read_exact(&mut bytes)?;
            *word = usize::from_le_bytes(bytes);
        }
        let [thread, number, server, kind, opcode, _, len, ..] = call;
        let mut page = Vec::new();
        let result = if number == SysCallNumber::MapMemory as usize {
            [3, PAGE, PAGE, 0, 0, 0, 0, 0]
        } else if number == SysCallNumber::Connect as usize {
            xous::Result::ConnectionID(NAMES as u32).to_args()
        } else if number == SysCallNumber::CreateServerId as usize {
            xous::Result::ServerID(SID::from_u32(1, 2, 3, 4)).to_args()
        } else if number == SysCallNumber::SendMessage as usize && kind == 1 {
            page.resize(len, 0);
            kernel.read_exact(&mut page)?;
            let mut used = 0;
            if server == NAMES {
                page[..4].fill(0);
                page[4..8].copy_from_slice(&(PDDB as u32).to_le_bytes());
            } else if let Some((answer, end)) = answers.lock().unwrap().get(&opcode) {
                page[..answer.len()].copy_from_slice(answer);
                used = *end;
            }
            xous::Result::MemoryReturned(xous::MemorySize::new(used), None).to_args()
        } else {
            xous::Result::Ok.to_args()
        };
        let mut answer = thread.to_le_bytes().to_vec();
        answer.extend(result.iter().flat_map(|word| word.to_le_bytes()));
        answer.extend_from_slice(&page);
        kernel.write_all(&answer)?;
    }
}

fn bases(open: &[&str]) -> (Vec<u8>, usize) {
    let list = std::array::from_fn(|i| open.get(i).unwrap_or(&"").to_string());
    let buf = Buffer::into_buf(PddbBasisList { list, num: open.len() as u32 }).unwrap();
    (buf.to_vec(), buf.used())
}

fn key_not_found() -> (Vec<u8>, usize) {
    let buf = Buffer::into_buf(PddbKeyRequest {
        basis_specified: true,
        basis: SYSTEM_BASIS.to_string(),
        dict: "signal.state".to_string(),
        key: "registration".to_string(),
        token: None,
        create_dict: false,
        create_key: false,
        alloc_hint: None,
        cb_sid: None,
        result: PddbRequestCode::NotFound,
    })
    .unwrap();
    (buf.to_vec(), buf.used())
}

fn dict_not_found() -> (Vec<u8>, usize) {
    let buf = Buffer::into_buf(PddbDictRequest {
        basis_specified: true,
        basis: SYSTEM_BASIS.to_string(),
        dict: "signal.state".to_string(),
        key: String::new(),
        index: 0,
        token: [1, 2, 3, 4],
        code: PddbRequestCode::NotFound,
        bulk_limit: None,
        key_count: 0,
        found_key_count: 0,
    })
    .unwrap();
    (buf.to_vec(), buf.used())
}

#[test]
fn a_request_fails_while_the_system_basis_is_locked() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    unsafe {
        std::env::set_var("XOUS_SERVER", listener.local_addr().unwrap().to_string());
        std::env::set_var("XOUS_PID", "1");
        std::env::set_var("XOUS_PROCESS_KEY", "01".repeat(16));
    }
    xous::arch::set_thread_id(1);
    let answers = Answers::default();
    let served = answers.clone();
    std::thread::spawn(move || serve(listener.accept()?.0, served));

    let key = key_not_found();
    let not_found = [
        (KEY_REQUEST, key.clone()),
        (DELETE_KEY, key.clone()),
        (DELETE_DICT, key),
        (KEY_COUNT_IN_DICT, dict_not_found()),
    ];
    answers.lock().unwrap().extend(not_found);

    let client = PddbClient::new().unwrap();
    let ask = |open: &[&str]| {
        let list = bases(open);
        answers.lock().unwrap().insert(LIST_BASIS, list);
        [
            client.open("signal.state", "registration", OpenOptions::default()).err().map(|e| e.kind),
            client.delete_key("signal.state", "registration").err().map(|e| e.kind),
            client.list_keys("signal.state").err().map(|e| e.kind),
            client.delete_dict("signal.state").err().map(|e| e.kind),
        ]
    };
    let absent = Some(ErrorKind::NotFound);
    assert_eq!(ask(&["second", SYSTEM_BASIS]), [absent, absent, absent, None]);
    assert_eq!(ask(&["second"]), [Some(ErrorKind::NotMounted); 4]);
}
