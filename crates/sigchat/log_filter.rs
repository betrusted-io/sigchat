#[cfg(target_os = "xous")]
use core::fmt::Write as _;
#[cfg(target_os = "xous")]
use core::sync::atomic::{AtomicU32, Ordering};

#[cfg(target_os = "xous")]
use log_server::api;
#[cfg(target_os = "xous")]
use num_traits::ToPrimitive;

const MUFFLED: &[&str] = &["presage", "libsignal", "libsignal_service", "libsignal_protocol", "zkgroup"];

// Lines of xous-core's chat library that hold typed keys or the text of a post.
const CHAT_TEXT: &[&str] = &[
    "got Chat UI RawKey",
    "Forwarding msg to Chat App",
    "Expected post at index",
    "Height mismatch of drawn versus pre-computed text",
    "No bounds computed for",
];

#[cfg(target_os = "xous")]
static CONN: AtomicU32 = AtomicU32::new(0);
#[cfg(target_os = "xous")]
static LOGGER: FilteredLogger = FilteredLogger {};

#[cfg(target_os = "xous")]
struct FilteredLogger;

fn muffled(target: &str) -> bool {
    MUFFLED.iter().any(|c| target == *c || target.strip_prefix(*c).is_some_and(|rest| rest.starts_with("::")))
}

fn redacted(target: &str, text: &str) -> String {
    if !cfg!(feature = "verbose-pii") && (target == "chat" || target.starts_with("chat::")) {
        if let Some(start) = CHAT_TEXT.iter().find(|s| text.starts_with(**s)) {
            return format!("{} <withheld>", start);
        }
    }
    if cfg!(feature = "link-uri-uart") && text.contains("sgnl://linkdevice") {
        return text.to_string();
    }
    presage_store_pddb::log_text(text)
}

#[cfg(target_os = "xous")]
struct ArgsWriter<'a> {
    buf: &'a mut [u8],
    len: usize,
}

#[cfg(target_os = "xous")]
impl core::fmt::Write for ArgsWriter<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.as_bytes() {
            if self.len >= self.buf.len() {
                break;
            }
            self.buf[self.len] = *b;
            self.len += 1;
        }
        Ok(())
    }
}

#[cfg(target_os = "xous")]
fn copy_bounded(dest: &mut [u8], src: &[u8]) -> u32 {
    let n = src.len().min(dest.len());
    dest[..n].copy_from_slice(&src[..n]);
    n as u32
}

#[cfg(target_os = "xous")]
impl log::Log for FilteredLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        if cfg!(feature = "verbose-upstream-logs") {
            return true;
        }
        !(metadata.level() >= log::Level::Info && muffled(metadata.target()))
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let cid = CONN.load(Ordering::Relaxed);
        if cid == 0 {
            return;
        }

        let mut log_record = api::LogRecord::default();
        log_record.line = core::num::NonZeroU32::new(record.line().unwrap_or_default());
        log_record.level = record.level() as u32;
        log_record.file_length =
            copy_bounded(&mut log_record.file, record.file().unwrap_or_default().as_bytes());
        log_record.module_length =
            copy_bounded(&mut log_record.module, record.module_path().unwrap_or_default().as_bytes());

        let mut writer = ArgsWriter { buf: &mut log_record.args, len: 0 };
        write!(writer, "{}", record.args()).ok();
        let written = writer.len;
        let text = redacted(record.target(), &String::from_utf8_lossy(&log_record.args[..written]));
        log_record.args_length = copy_bounded(&mut log_record.args, text.as_bytes());

        let buf = unsafe {
            xous::MemoryRange::new(
                &log_record as *const api::LogRecord as usize,
                core::mem::size_of::<api::LogRecord>(),
            )
            .unwrap()
        };
        xous::send_message(
            cid,
            xous::Message::new_lend(api::Opcode::LogRecord.to_usize().unwrap(), buf, None, None),
        )
        .ok();
    }

    fn flush(&self) {}
}

#[cfg(target_os = "xous")]
pub fn init() -> Result<(), ()> {
    let cid = xous::connect(xous::SID::from_bytes(b"xous-log-server ").unwrap()).or(Err(()))?;
    CONN.store(cid, Ordering::Relaxed);
    log::set_logger(&LOGGER).or(Err(()))?;
    log::set_max_level(log::LevelFilter::Info);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{CHAT_TEXT, muffled, redacted};

    #[cfg(not(feature = "verbose-pii"))]
    #[test]
    fn shortens_an_identifier_inside_an_error_text() {
        assert_eq!(
            redacted(
                "xous_signal_worker",
                "attempt 1 Err: Untrusted identity key with 84e2d5a0-1b2c-4d3e-9f00-aabbccddeeff.1"
            ),
            "attempt 1 Err: Untrusted identity key with ..eeff.1"
        );
    }

    #[cfg(not(feature = "verbose-pii"))]
    #[test]
    fn withholds_typed_keys_and_post_text_of_the_chat_library() {
        assert_eq!(redacted("chat", "got Chat UI RawKey :104:0:0:0:"), "got Chat UI RawKey <withheld>");
        assert_eq!(
            redacted(
                "chat",
                "Forwarding msg to Chat App: Envelope { body: Scalar(ScalarMessage { arg1: 104 }) }"
            ),
            "Forwarding msg to Chat App <withheld>"
        );
        assert_eq!(
            redacted(
                "chat::ui",
                "Height mismatch of drawn versus pre-computed text (expected 9, got 8) for hi"
            ),
            "Height mismatch of drawn versus pre-computed text <withheld>"
        );
        assert_eq!(redacted("chat::ui", "Event Focus"), "Event Focus");
        assert_eq!(redacted("chatter", "No bounds computed for hi"), "No bounds computed for hi");
    }

    #[test]
    fn the_chat_library_still_uses_the_withheld_words() {
        let source = concat!(
            include_str!("../../../xous-core/libs/chat/src/lib.rs"),
            include_str!("../../../xous-core/libs/chat/src/ui.rs")
        );
        for start in CHAT_TEXT {
            assert!(source.contains(&format!("\"{}", start)), "{:?} is gone", start);
        }
    }

    #[cfg(feature = "link-uri-uart")]
    #[test]
    fn leaves_the_link_uri_whole_for_automated_linking() {
        let line = format!("link URL = sgnl://linkdevice?{}", "uuid=84e2d5a0-1b2c-4d3e-9f00-aabbccddeeff");
        assert_eq!(redacted("sigchat", &line), line);
    }

    #[test]
    fn muffles_upstream_crates() {
        assert!(muffled("presage"));
        assert!(muffled("presage::manager::linking"));
        assert!(muffled("libsignal_service::push_service"));
        assert!(muffled("libsignal_protocol::group_cipher"));
        assert!(muffled("zkgroup::api"));
    }

    #[test]
    fn does_not_muffle_our_own_crates() {
        assert!(!muffled("presage_store_pddb"));
        assert!(!muffled("presage_store_pddb::backend_pddb"));
        assert!(!muffled("sigchat::msgreq"));
        assert!(!muffled("xous_signal_worker"));
        assert!(!muffled("xous_net_bridge::ws_pump"));
    }

    #[test]
    fn does_not_muffle_unrelated_targets() {
        assert!(!muffled(""));
        assert!(!muffled("net"));
        assert!(!muffled("libsignalfoo"));
    }
}
