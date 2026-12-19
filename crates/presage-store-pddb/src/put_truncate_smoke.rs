use crate::KvBackend;
use crate::backend_pddb::PddbBackend;

const DICT: &str = "sigchat.put_truncate_smoke";
const KEY: &str = "buffer";
const LARGE_LEN: usize = 50_000;
const SMALL_LEN: usize = 10_000;
const LARGE_MARKER: u8 = 0xAA;
const SMALL_MARKER: u8 = 0x55;

#[derive(Debug)]
pub enum SmokeResult {
    Pass,
    Fail { expected_len: usize, actual_len: usize, sample_tail: Vec<u8> },
    Error(String),
}

pub fn smoke_put_truncates(backend: &PddbBackend) -> SmokeResult {
    let large = vec![LARGE_MARKER; LARGE_LEN];
    if let Err(e) = backend.put(DICT, KEY, &large) {
        return SmokeResult::Error(format!("put(LARGE): {}", e));
    }
    match backend.get(DICT, KEY) {
        Ok(Some(v)) if v.len() == LARGE_LEN => {}
        Ok(Some(v)) => {
            let _ = backend.delete(DICT, KEY);
            return SmokeResult::Error(format!("LARGE round-trip len={}, want {}", v.len(), LARGE_LEN));
        }
        Ok(None) => return SmokeResult::Error("get(LARGE) returned None".to_string()),
        Err(e) => {
            let _ = backend.delete(DICT, KEY);
            return SmokeResult::Error(format!("get(LARGE): {}", e));
        }
    }

    let small = vec![SMALL_MARKER; SMALL_LEN];
    if let Err(e) = backend.put(DICT, KEY, &small) {
        let _ = backend.delete(DICT, KEY);
        return SmokeResult::Error(format!("put(SMALL): {}", e));
    }
    let got = match backend.get(DICT, KEY) {
        Ok(Some(v)) => v,
        Ok(None) => return SmokeResult::Error("get(SMALL) returned None".to_string()),
        Err(e) => {
            let _ = backend.delete(DICT, KEY);
            return SmokeResult::Error(format!("get(SMALL): {}", e));
        }
    };
    let _ = backend.delete(DICT, KEY);

    let tail = got[got.len().saturating_sub(16)..].to_vec();
    if got.len() == SMALL_LEN && got.iter().all(|&b| b == SMALL_MARKER) {
        SmokeResult::Pass
    } else {
        SmokeResult::Fail { expected_len: SMALL_LEN, actual_len: got.len(), sample_tail: tail }
    }
}
