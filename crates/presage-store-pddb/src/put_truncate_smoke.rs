use crate::KvBackend;
use crate::backend_pddb::PddbBackend;

const DICT: &str = "sigchat.put_truncate_smoke";
const KEY: &str = "buffer";
const LARGE_LEN: usize = 50_000;
const SMALL_LEN: usize = 10_000;
const LARGE_MARKER: u8 = 0xAA;
const PAGE_LEN: usize = 4064;
const TAIL_IN_ONE_PAGE: usize = 25;
const TAIL_ACROSS_PAGES: usize = SMALL_LEN % PAGE_LEN + 12;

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

    let small: Vec<u8> = (0..SMALL_LEN).map(|i| (i % 151) as u8).collect();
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
    let tails = [TAIL_IN_ONE_PAGE, TAIL_ACROSS_PAGES].map(|len| (len, backend.get_tail(DICT, KEY, len)));
    let _ = backend.delete(DICT, KEY);
    for (len, tail) in tails {
        match tail {
            Ok(Some(t)) if t == small[SMALL_LEN - len..] => {}
            Ok(Some(t)) => return SmokeResult::Error(format!("get_tail({}): wrong, len={}", len, t.len())),
            Ok(None) => return SmokeResult::Error(format!("get_tail({}) returned None", len)),
            Err(e) => return SmokeResult::Error(format!("get_tail({}): {}", len, e)),
        }
    }

    let tail = got[got.len().saturating_sub(16)..].to_vec();
    if got == small {
        SmokeResult::Pass
    } else {
        SmokeResult::Fail { expected_len: SMALL_LEN, actual_len: got.len(), sample_tail: tail }
    }
}
