#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

mod api;
mod convert;
mod dialogue;
mod msgreq;
mod store;
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use api::*;
use async_channel::{bounded, Sender};
use chat::{Chat, Event as ChatEvent};
use gam::MenuPayload;
use locales::t;
use num_traits::*;
use presage_store_pddb::{KvBackend, PddbStore};
use sigchat::SigChat;
use uuid::Uuid;
use xous::{Message, CID};
use xous_ipc::Buffer;
use xous_signal_worker::{Cmd, Event, run_signal_worker};

/// `__getrandom_v03_custom` implementation backed by xous-core's
/// TRNG service.
///
/// Looks up the TRNG SID via `xous-api-names`, then calls
/// `Trng::fill_buf`. `fill_buf` takes `&mut [u32]` so this shim
/// casts from `*mut u8` to a `[u32; 1020]` scratch buffer, copies
/// the filled bytes back to `dest`, and handles a possible odd
/// tail (`len % 4 != 0`) with one final 1-word read.
///
/// The signature mirrors `getrandom::backends::custom`. A
/// thread-local `Trng` cell preserves the IPC connection across
/// calls so each `getrandom` entry reuses the same SID handshake.
///
/// # Trust boundary
///
/// This routes every `getrandom` call from libsignal, rustls, and
/// the rest of the dependency tree to the xous-core TRNG service.
/// Everything cryptographic on the device depends on this returning
/// real entropy.
///
/// # Errors
///
/// Returns `getrandom::Error::UNSUPPORTED` if the TRNG IPC call
/// fails. The thread-local `OnceCell` initialization may panic via
/// the inner `expect` if `xous-names` or the TRNG service are
/// unreachable at first use — that is a fatal misconfiguration of
/// the Xous image, not a recoverable runtime condition.
///
/// # Safety
///
/// Implements an `unsafe extern "Rust"` symbol that the
/// `getrandom` crate's custom backend mechanism resolves at link
/// time. Caller (the `getrandom` crate) guarantees `dest` is valid
/// for `len` bytes; this function only writes into `dest[..len]`.
#[cfg(target_os = "xous")]
#[unsafe(no_mangle)]
unsafe extern "Rust" fn __getrandom_v03_custom(dest: *mut u8, len: usize) -> Result<(), getrandom::Error> {
    use std::cell::OnceCell;
    thread_local! {
        static TRNG: OnceCell<trng::Trng> = const { OnceCell::new() };
    }

    if len == 0 {
        return Ok(());
    }

    TRNG.with(|cell| -> Result<(), getrandom::Error> {
        let trng = cell.get_or_init(|| {
            let xns = xous_names::XousNames::new().expect("connect to xous-names");
            trng::Trng::new(&xns).expect("connect to TRNG service")
        });

        // Fill the aligned u32 prefix in chunks of <=1020 words (the
        // max `fill_buf` accepts per call, per `services/trng/src/
        // lib.rs:64`).
        let words = len / 4;
        let mut filled_bytes = 0usize;
        let mut remaining_words = words;
        while remaining_words > 0 {
            let chunk = remaining_words.min(1020);
            let mut buf = [0u32; 1020];
            trng.fill_buf(&mut buf[..chunk]).map_err(|_| getrandom::Error::UNSUPPORTED)?;
            unsafe {
                core::ptr::copy_nonoverlapping(buf.as_ptr() as *const u8, dest.add(filled_bytes), chunk * 4);
            }
            filled_bytes += chunk * 4;
            remaining_words -= chunk;
        }

        // Tail bytes (len not a multiple of 4): pull one extra word
        // and copy the leading bytes.
        let tail = len - filled_bytes;
        if tail > 0 {
            let mut scratch = [0u32; 1];
            trng.fill_buf(&mut scratch).map_err(|_| getrandom::Error::UNSUPPORTED)?;
            unsafe {
                core::ptr::copy_nonoverlapping(scratch.as_ptr() as *const u8, dest.add(filled_bytes), tail);
            }
        }

        Ok(())
    })
}


/// Capacity of the [`Cmd`] and [`Event`] async channels between
/// the UI and the worker.
///
/// Sized for the UI's typical command pattern: a small handful of
/// commands in flight at any time (link, send, sync, account
/// info). The worker drains commands eagerly so back-pressure on
/// the UI side is unlikely on real workloads.
///
/// Capacity tradeoff: the `event_tx` cap bounds how many
/// back-pressured `Event::Message` emissions
/// `xous_signal_worker::manager_task` can buffer before its
/// `event_tx.send(...).await` blocks the worker's receive stream.
/// Too small → an idle or slow UI stalls inbound receive; too large
/// → unbounded memory on a poorly-behaved peer with high message
/// flux. 16 is the negotiated middle: enough for a bursty receive
/// from a chat the user just opened, small enough to keep the
/// post-Drop bare-`String` body exposure window bounded (SecretBox
/// wrapping of message bodies is tracked in issue #37, item 3).
const CHAN_CAP: usize = 16;


use crate::dialogue::{SendStatus, ThreadMessage};
use crate::msgreq::{GateOutcome, PendingMsg, RequestStore};
use crate::store::MessageStore;

/// From xas (crates/xous-app-signal/src/gam_app.rs): the screen
/// state machine the app state and the worker-event handler
/// reference.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Screen {
    /// Terminal-style landing page: logo over a boot log whose lines
    /// appear as init stages actually complete. Enter (or F2) leaves
    /// for the overview at any time; F1 links from here when the log
    /// reports no account.
    Boot,
    /// Pre-link app menu (Link / About / Help). Post-link the menu
    /// is reduced to About / Help; the post-link landing screen is
    /// [`Self::Home`] and the per-link control surface is
    /// [`Self::Settings`].
    Menu,
    About,
    /// Transient screen shown while waiting for the worker's
    /// `Event::LinkUrl`. The QR-code modal opens on top of this
    /// screen when the URL arrives.
    Linking,
    /// Wipe in progress. Exits only on `Event::LoggedOut`, which the
    /// worker emits whether or not the clear succeeded. Deliberately
    /// keyless: a half-done wipe is worse than waiting.
    Wiping,
    /// Terminal link banner. Auto-transitions to [`Self::Home`] on
    /// `Success` after the user presses Enter; Enter on `Failure`
    /// returns to the pre-link Menu.
    Linked {
        kind: LinkedKind,
    },
    /// Post-link landing: conversation list. Default screen after
    /// `Event::LinkComplete`.
    Home,
    /// Per-conversation history view plus the in-screen compose
    /// box.
    Thread {
        uuid: Uuid,
    },
    /// Post-link settings sub-menu (Profile / Help / About /
    /// Logout). Reachable via F4 (or Esc) from [`Self::Home`].
    Settings,
    /// Account info display (Name / Number / ACI).
    Profile,
    /// FAQ + issue-tracker pointer.
    Help,
    /// Preflight failed: no Wi-Fi link or no DHCP lease. Shown
    /// instead of attempting any network operation. Enter re-runs
    /// the check; on success, transitions to the screen the user
    /// was trying to reach (encoded in `next`).
    NoInternet {
        next: NextScreenAfterInternet,
        reason: String,
    },
}

/// What to do when the no-internet preflight clears. Embedded in
/// `Screen::NoInternet` so the retry-on-Enter path knows where to
/// transition.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NextScreenAfterInternet {
    /// Pre-link path: the user was trying to Link.
    Link,
    /// Post-link path: the user was on Home (the post-link landing).
    Home,
}

/// Outcome of the link flow. Carried in `Screen::Linked` so the
/// renderer knows whether to show the success or failure banner.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LinkedKind {
    Success,
    Failure,
}

/// From xas (crates/xous-app-signal/src/main.rs).
/// Construct the [`PddbStore`] the worker will use.
///
/// Selects backend based on feature flags:
///
/// - default (hosted / smoke / probe-flow / probe-pddb): in-memory mock backend.
/// - `pddb-real` on rv32-xous: real `PddbStore::with_pddb_backend`. On connect failure (PDDB service not yet
///   up), logs a warning and falls back to mock so the binary still boots.
///
/// # Trust boundary
///
/// The returned [`PddbStore`] is the only persistence boundary for
/// Signal-Protocol state. The mock backend is plaintext and is for
/// hosted / probe builds only — production images must be built
/// with `pddb-real` enabled.
/// The bool is "the store really mounted the PDDB": it feeds the
/// boot log's pddb line, whose value slot shows the basis name only
/// when this is true (boot_pddb_line).
///
/// The third element is the raw [`KvBackend`] handle the app keeps
/// for its own small dict, `signal.request_state` (crate::msgreq).
/// It is the INNER backend, deliberately not the store's
/// [`BufferingBackend`] wrapper: a request decision written during
/// an open send batch must persist immediately, never deferred into
/// a batch that an abort could throw away.
#[cfg(feature = "pddb-real")]
fn build_store() -> (PddbStore, bool, Arc<dyn KvBackend>) {
    match presage_store_pddb::PddbBackend::connect() {
        Ok(b) => {
            log::info!("xas: store=PDDB (real)");
            let backend: Arc<dyn KvBackend> = Arc::new(b);
            // Same construction with_pddb_backend uses: buffering
            // wrapper over the real backend.
            (PddbStore::new_buffering(backend.clone()), true, backend)
        }
        Err(e) => {
            log::warn!("xas: PDDB connect failed ({}); falling back to mock", e);
            let backend: Arc<dyn KvBackend> = Arc::new(presage_store_pddb::MockBackend::new());
            (PddbStore::new(backend.clone()), false, backend)
        }
    }
}

/// Mock-backend variant of [`build_store`] for builds without the
/// `pddb-real` feature.
///
/// # Security
///
/// The mock backend keeps every store byte in plaintext RAM,
/// suitable only for hosted-mode iteration and the Renode-driven
/// probe binaries. Never select this variant for a binary intended
/// to hold real registration data.
///
/// The returned [`KvBackend`] handle (for `signal.request_state`,
/// see the pddb-real variant's doc) shares the same in-RAM mock the
/// worker's store writes through.
#[cfg(not(feature = "pddb-real"))]
fn build_store() -> (PddbStore, bool, Arc<dyn KvBackend>) {
    log::info!("xas: store=mock");
    let backend: Arc<dyn KvBackend> = Arc::new(presage_store_pddb::MockBackend::new());
    (PddbStore::new(backend.clone()), false, backend)
}

/// In-RAM message cap, from xas gam_app.rs:96. seed() bypasses it so
/// the mock history can exceed it deliberately.
const INBOX_CAPACITY: usize = 5;

/// The migrated App state, minus everything the hand-rolled renderer
/// owned. Compared to xas's App (gam_app.rs), gam/content/bounds are
/// gone (the GAM context lives inside libs/chat and this app never
/// draws), compose_buffer is gone (compose arrives as a whole IME
/// line at SigchatOp::Post), and the cursor fields selected,
/// settings_selected are gone (MenuMatic and modals own navigation).
/// The write_* renderers dissolved into libs/chat surfaces.
struct AppStub {
    screen: Screen,
    linked: bool,
    store: MessageStore,
    llio: llio::Llio,
    home_focus: usize,
    last_status: String,
    linking_in_progress: bool,
    account_device_name: Option<String>,
    account_aci: Option<String>,
    account_phone: Option<String>,
    account_query_pending: bool,
    username_lookup_in_progress: bool,
    username_lookup_pending: Option<String>,
    /// Conversation uuids in overview post order (oldest activity
    /// first, matching the Dialogue's timestamp sort).
    /// `overview_sel` is a plain 0-based index into
    /// `overview_uuids`; posts and uuids share indices (the R3
    /// header post and its +1 offset are gone, the app title lives
    /// in the status line now).
    ///
    /// This mirrors the chat server's own post selection
    /// (libs/chat ui.rs:451-481, post_select): from no selection both
    /// directions land on the newest row (index len() - 1), then
    /// single steps with clamping down to 0 (the oldest conversation)
    /// or up to len() - 1, and the Top and Bottom events resync the
    /// ends the same way.
    overview_uuids: Vec<Uuid>,
    overview_sel: Option<usize>,
    /// Timestamp counter for boot-log posts. Dialogue::post_add
    /// replaces a post when author and timestamp both match, so log
    /// lines take 1, 2, 3, ... instead of wall-clock milliseconds
    /// that could collide within one batch.
    boot_ts: u64,
    /// The boot_ts of the "signal status" boot-log line, so its
    /// later off/connecting/connected states can re-post at the same
    /// timestamp and update the line in place instead of appending a
    /// new one.
    boot_servers_ts: Option<u64>,
    /// The boot_ts of the account boot-log line. Set when the line
    /// first posts, whether as "(not linked)" (AccountInfo(Err) on
    /// the boot screen) or with the phone number; boot_account_lines
    /// re-posts at this timestamp so a later link or resume replaces
    /// the row in place instead of appending a duplicate.
    boot_account_ts: Option<u64>,
    /// Same, for the "device name" boot-log line.
    boot_device_ts: Option<u64>,
    /// The "not linked" boot lines print once, though the account
    /// probe (and its error) can repeat on every focus.
    boot_notlinked_noted: bool,
    /// The one-time status-line hint explaining that "delivered" is
    /// the final state fires the first time any row reaches
    /// `Delivered` this session and never again
    /// (ignore/notes-r4-marks.md section 5.4).
    delivered_hint_shown: bool,
    /// True when `last_status` holds a one-shot toast (the delivered
    /// hint, a username-lookup result) rather than a genuinely
    /// persistent banner (link progress, the terminal auth/conflict
    /// banners, an in-flight receive/send error). `render` clears
    /// both this flag and `last_status` right after painting it once,
    /// so the toast is on screen for exactly one render tick instead
    /// of sticking around until some unrelated later event happens to
    /// overwrite it. ISSUES r4 row 13: wave 3 found "looking up
    /// username ..." and the delivered hint both still on screen
    /// minutes after their operations finished, through a thread
    /// switch and back to the overview.
    last_status_one_shot: bool,
    /// Connection to the time server for the UTC-to-local offset the
    /// author headers need (ISSUES r5 row 15). Constructed once at
    /// startup; `LocalTime::new` panics only if the dns service is
    /// absent from the image, and it is present on hosted and
    /// hardware alike.
    localtime: llio::LocalTime,
    /// Local UTC offset in whole-minute milliseconds, or None when
    /// the system wall clock has never been set (the status bar's
    /// "Set Time" state). Refreshed at boot and on focus; when None
    /// the headers render UTC with an explicit Z suffix.
    tz_offset_ms: Option<i64>,
    /// Inbound messages waiting for their sender's name (ISSUES r5
    /// row 14). FIFO, and flushed strictly from the front, so
    /// per-thread order can never invert.
    held: VecDeque<Held>,
    /// ACIs a hold has already been spent on this boot. A peer the
    /// server has no name for costs one delay, not one per message.
    hold_attempted: HashSet<Uuid>,
    /// Deadline feed to the xas-hold-timer thread: one deadline (unix
    /// ms) pushed per hold, monotone by construction, so the FIFO
    /// channel keeps them ordered.
    hold_tx: Sender<u64>,
    /// Message-request state (ISSUES r5 row 16): the RAM cache of
    /// the signal.request_state PDDB dict plus the per-thread
    /// pending buffers. See crate::msgreq.
    reqs: RequestStore,
    /// Set by `wipe_and_quit` right before it sends `Cmd::Logout`,
    /// cleared by the `Event::LoggedOut` handler the moment it reads
    /// it (ISSUES r7 row 29). Distinguishes "this LoggedOut is the
    /// wipe's" from any other future path that might fire the same
    /// event, so `finish_wipe_and_quit`'s PDDB sweep and process-quit
    /// only ever run as the continuation of a user-confirmed wipe.
    wipe_quit_pending: bool,
}

impl AppStub {
    fn new(hold_tx: Sender<u64>, kv_backend: Arc<dyn KvBackend>) -> Self {
        let xns = xous_names::XousNames::new().unwrap();
        AppStub {
            screen: Screen::Menu,
            linked: false,
            store: MessageStore::new(INBOX_CAPACITY),
            llio: llio::Llio::new(&xns),
            home_focus: 0,
            last_status: String::new(),
            linking_in_progress: false,
            account_device_name: None,
            account_aci: None,
            account_phone: None,
            account_query_pending: false,
            username_lookup_in_progress: false,
            username_lookup_pending: None,
            overview_uuids: Vec::new(),
            overview_sel: None,
            boot_ts: 0,
            boot_servers_ts: None,
            boot_account_ts: None,
            boot_device_ts: None,
            boot_notlinked_noted: false,
            delivered_hint_shown: false,
            last_status_one_shot: false,
            localtime: llio::LocalTime::new(),
            tz_offset_ms: None,
            held: VecDeque::new(),
            hold_attempted: HashSet::new(),
            hold_tx,
            reqs: RequestStore::new(kv_backend),
            wipe_quit_pending: false,
        }
    }

    /// Refresh the cached UTC-to-local offset from the time server.
    /// Called once at startup (`startup == true`, always logs) and on
    /// every focus (logs only when the value changes), so the
    /// `sigchat/time:` line is the wave-3 citation for which form the
    /// headers render (ISSUES r5 row 15, time source verdict).
    fn refresh_tz_offset(&mut self, startup: bool) {
        let local = self.localtime.get_local_time_ms();
        let wallclock_init = local.is_some();
        let off = local.and_then(|l| local_offset_ms_from(l as i64, unix_now_ms() as i64));
        if startup || off != self.tz_offset_ms {
            log::info!(
                "sigchat/time: offset_ms={} source={} wallclock_init={}",
                off.map(|o| o.to_string()).unwrap_or_else(|| "none".to_string()),
                if off.is_some() { "llio-localtime" } else { "utc-fallback" },
                wallclock_init,
            );
        }
        self.tz_offset_ms = off;
    }

    /// Set a transient, one-shot status-line hint: shown for exactly
    /// the next render, then cleared automatically (see
    /// `last_status_one_shot` and `render`). Use for toasts whose
    /// operation has already finished by the time the text is set
    /// (a lookup result, the one-time delivered explainer) — never
    /// for an ongoing condition the user still needs to see next
    /// tick (link progress, an in-flight receive/send error, the
    /// terminal auth/conflict banners), which should keep setting
    /// `last_status` directly instead.
    fn set_transient_hint(&mut self, text: impl Into<String>) {
        self.last_status = text.into();
        self.last_status_one_shot = true;
    }

    /// Set an ongoing-condition status-line banner: an in-flight
    /// lookup, a receive/send error, the terminal auth/conflict
    /// banners. Persists across renders and screen changes until
    /// something explicitly replaces or clears it — never
    /// self-clears the way `set_transient_hint` does. Also resets
    /// `last_status_one_shot` to false, which matters when this runs
    /// after a one-shot hint was set earlier in the same
    /// worker-event batch: without the reset, the stale flag would
    /// wipe this banner after its first paint too.
    fn set_persistent_status(&mut self, text: impl Into<String>) {
        self.last_status = text.into();
        self.last_status_one_shot = false;
    }

    /// Unconditionally drop whatever is in `last_status`, one-shot or
    /// persistent. For full state resets (LoggedOut, a resumed link)
    /// where any leftover hint is definitely stale, unlike
    /// `clear_stale_hint`'s narrower one-shot-only clear.
    fn clear_status(&mut self) {
        self.last_status.clear();
        self.last_status_one_shot = false;
    }

    /// Drop a stale one-shot hint immediately, without waiting for
    /// the next render tick to age it out. Called at the top of
    /// screen-transition functions (`open_thread`, `show_overview`)
    /// so a hint left over from whatever the user was just doing
    /// (looking up a username, sending into a group thread) never
    /// rides along into the screen it navigated to (ISSUES r4 row
    /// 13). A genuinely persistent banner (link progress, an
    /// in-flight receive/send error, the terminal auth/conflict
    /// banners) never sets `last_status_one_shot`, so this leaves
    /// those untouched across a screen change, same as before.
    fn clear_stale_hint(&mut self) {
        if self.last_status_one_shot {
            self.last_status.clear();
            self.last_status_one_shot = false;
        }
    }

    /// Return App state to the never-linked baseline: wipe the store
    /// and the cached account tuple. Shared by the `Event::LoggedOut`,
    /// `Event::SignalAuthExpired`, and `Event::SignalConflictingDevice`
    /// arms; the caller sets (or clears) `last_status` for its
    /// specific banner and triggers the re-render.
    /// (xas gam_app.rs:323-341, minus the dead cursor and compose
    /// fields.)
    fn reset_to_unlinked(&mut self) {
        self.linked = false;
        self.store.clear();
        self.home_focus = 0;
        self.linking_in_progress = false;
        // Also drop any in-flight username lookup: a stale
        // Event::UsernameResolveResult arriving after the wipe would
        // otherwise pass handle_username_resolve_result's staleness
        // guard and open a Thread screen (or clobber the re-link
        // banner) on an unlinked app.
        self.username_lookup_in_progress = false;
        self.username_lookup_pending = None;
        self.account_device_name = None;
        self.account_aci = None;
        self.account_phone = None;
        self.overview_uuids.clear();
        self.overview_sel = None;
        // The hold queue was flushed by the terminal-event arm before
        // this reset; clearing here is belt and braces, and the
        // per-boot hold ledger starts over with the next account.
        self.held.clear();
        self.hold_attempted.clear();
        // Request decisions belong to the wiped account: drop the
        // RAM cache and buffers and delete signal.request_state, so
        // a future link never inherits this account's accept list.
        self.reqs.wipe();
        self.screen = Screen::Menu;
        self.wipe_quit_pending = false;
    }

    /// The status line's base text: the app title with the link
    /// state as a parenthetical (ISSUES r4 row 10, the vault-style
    /// identity-in-the-top-line pattern from
    /// ignore/notes-r4-statusbar.md section 3). "(unlinked)" is a
    /// claim, not a default: it is shown only once a lookup has
    /// actually come back saying so; while one is in flight, or we
    /// are linked but the account fields have not arrived, the state
    /// reads "(linking...)". The phone number and device name left
    /// this line; they live in the boot log's account rows and the
    /// F1 Profile info screen.
    fn status_base(&self) -> &'static str {
        status_base_text(self.linked, self.account_query_pending, self.account_phone.is_some())
    }

    /// The open thread's peer label, best-known: contact/profile name
    /// resolved from a real message, else a typed-and-resolved
    /// username, else the short-uuid fallback (see
    /// `dialogue::rebuild_summaries` and `dialogue::apply_username_hints`
    /// for the priority order). Falls back to the raw username hint
    /// when the conversation has no dialogue summary yet (New Chat by
    /// username, before the first message is sent). `None` only when
    /// neither exists, e.g. a thread opened by typing a raw uuid.
    fn peer_label(&self, uuid: Uuid) -> Option<String> {
        self.store
            .dialogues()
            .iter()
            .find(|d| d.uuid == uuid)
            .map(|d| d.display_name.clone())
            .or_else(|| self.store.peer_username(uuid).map(|s| s.to_string()))
    }

    /// Repaint: the composed status line into the status bar, then a
    /// chat redraw. Everything else on screen is the Dialogue, which
    /// the chat server owns. The status line always starts with
    /// "sigchat" (ISSUES r9 row 37: a thread's status used to lead
    /// with the peer name instead); in a Thread it then names who
    /// you're talking to ("sigchat: conversation with Alice") so the person
    /// is never only a row you've scrolled away from, and everywhere
    /// else it names the screen you're on ("sigchat: conversation
    /// list").
    ///
    /// The line is painted immediately with set_status_text, the
    /// mtxchat pattern (apps/mtxchat/src/lib.rs:99-100):
    /// set_status_idle_text alone only lands on a busy(true) to
    /// busy(false) transition (libs/chat ui.rs:614-616), so on a run
    /// that never linked on camera the libs/chat i18n default "Use
    /// <- to raise menu" stayed on screen forever (ISSUES r4 row 10,
    /// ignore/notes-r4-statusbar.md section 1). The paint is guarded
    /// on the link ceremony so its staged busy text (start_link,
    /// Event::LinkUrl) is not clobbered; the idle-text call stays
    /// unconditional so the busy-to-idle transition lands on the
    /// right string.
    ///
    /// A one-shot hint in `last_status` (see `set_transient_hint`) is
    /// painted into `status` by `compose_status_text` exactly once:
    /// after this repaint, it is cleared here so the next render
    /// (whenever it comes) reads the plain base status instead of a
    /// stale toast (ISSUES r4 row 13).
    fn render(&mut self, sigchat: &SigChat) {
        let peer = match self.screen {
            Screen::Thread { uuid } => self.peer_label(uuid),
            _ => None,
        };
        // Who you are talking to, in their own terms: the typed
        // username and the number seen on their envelopes, joined by a
        // slash when both are known and omitted entirely when neither
        // is (ISSUES r11 row 45). Never invented: both come from
        // recorded identity, not from message text.
        let peer_ident = match self.screen {
            Screen::Thread { uuid } => {
                let parts: Vec<&str> =
                    vec![self.store.peer_username(uuid), self.store.peer_phone(uuid)].into_iter().flatten().collect();
                if parts.is_empty() { None } else { Some(parts.join("/")) }
            }
            _ => None,
        };
        let status = compose_status_text(
            self.status_base(),
            peer.as_deref(),
            peer_ident.as_deref(),
            &self.last_status,
            self.store.total_unread(),
        );
        // Screen::Wiping gets the same guard as the link ceremony
        // (linking_in_progress): wipe_and_quit stages its own busy
        // text ("Wiping Signal data...") before calling render, and
        // this repaint must not clobber it with the ordinary base
        // status line while the wipe is in flight (ISSUES r7 row 29).
        if !self.linking_in_progress && !matches!(self.screen, Screen::Wiping) {
            sigchat.set_status_text(&status);
        }
        sigchat.set_status_idle_text(&status);
        sigchat.redraw();
        if self.last_status_one_shot {
            self.last_status.clear();
            self.last_status_one_shot = false;
        }
    }
}

/// Pure composition of the status-line text `render` paints: the
/// app-title base (which always starts with "sigchat", carrying the
/// link-state parenthetical when there is one), a colon-led screen
/// label naming either the peer (Thread) or the conversation list
/// (everywhere else), the transient `last_status` hint if any, and
/// the unread-count suffix if any. Split out of `render` so this
/// composition is unit-testable without a live SigChat/GAM connection
/// (ISSUES r4 row 13: the ordering and the empty-hint case, which is
/// what the screen looks like right after a one-shot hint
/// self-clears, are both worth pinning).
///
/// ISSUES r9 rows 37-39 (maintainer review of the r7/r8 video):
/// the peer used to lead ahead of "sigchat" ("Alice  sigchat  ..."),
/// which broke the "always starts with sigchat" rule, and the Home
/// screen's unread count was a bare "  N unread" suffix with no
/// parentheses. This composition replaces both: "sigchat" (plus its
/// link-state parenthetical) always leads, "sigchat: chat with
/// Alice" in a Thread, "sigchat: conversation list" on Home (and
/// every other non-Thread screen, since compose_status_text has no
/// finer-grained screen signal than `peer`), and "(N unread)" trails
/// only when `unread` is nonzero.
fn compose_status_text(
    base: &str,
    peer: Option<&str>,
    peer_ident: Option<&str>,
    last_status: &str,
    unread: u32,
) -> String {
    let mut status = match peer {
        Some(peer) => match peer_ident {
            Some(ident) => format!("{}: conversation with {} ({})", base, peer, ident),
            None => format!("{}: conversation with {}", base, peer),
        },
        None => format!("{}: conversation list", base),
    };
    if !last_status.is_empty() {
        status = format!("{}  {}", status, last_status);
    }
    if unread > 0 {
        status = format!("{} ({} unread)", status, unread);
    }
    status
}

/// Pure text picker behind [`AppStub::status_base`], split out so the
/// three states are unit-testable without an AppStub (whose
/// constructor needs a live xous-names connection). States:
/// "sigchat" once linked with the account fields loaded,
/// "sigchat (linking...)" while an account lookup is pending or the
/// fields have not arrived yet, "sigchat (unlinked)" once a lookup
/// has come back negative.
///
/// A completed link outranks a lookup still in flight: once the
/// account fields are here, the header says so.
fn status_base_text(linked: bool, query_pending: bool, phone_loaded: bool) -> &'static str {
    if linked && phone_loaded {
        "sigchat"
    } else if query_pending || linked {
        "sigchat (linking...)"
    } else {
        "sigchat (unlinked)"
    }
}

/// The send-state word for an outgoing row. Words, not glyphs: the
/// ASCII `v` marks earned three review rounds of "looks like it was
/// never received" (ISSUES r4 rows 5/6; the design faults are
/// enumerated in ignore/notes-r4-marks.md section 3.3). The ladder
/// these words walk is `sending` (composed) → `sent` (Signal server
/// accepted) → `delivered` (the peer's device acknowledged), or
/// `NOT SENT` on failure; `delivered` is terminal against peers that
/// never send read receipts, signal-cli included.
fn status_label(status: SendStatus) -> &'static str {
    match status {
        SendStatus::Pending => "sending",
        SendStatus::Sent => "sent",
        SendStatus::Delivered => "delivered",
        SendStatus::Failed => "NOT SENT",
    }
}

/// Best display label for a message's author, rendered as the first
/// line of every incoming bubble (ISSUES r4 row 7). Preference order
/// matches the overview's chain, minus the thread title (in a group
/// the title names the group, not the author): the worker's resolved
/// `author_label` (contact name, else profile name via
/// `Event::ContactResolved`, else phone), then the typed-username
/// hint, then a short-uuid fallback. The fallback derives from the
/// raw author label rather than the thread uuid, so authors inside a
/// group thread (filed under a pseudo-thread uuid) stay
/// distinguishable. Flattened and capped at 24 characters so the
/// label can never be the line that wraps (260 px text column at
/// about 5.6 px per Regular glyph; ignore/notes-r4-identity.md).
fn author_display(m: &ThreadMessage, store: &MessageStore) -> String {
    let label = if !crate::dialogue::looks_like_raw_uuid(&m.author_label) {
        m.author_label.clone()
    } else if let Some(hint) = store.peer_username(m.uuid) {
        hint.to_string()
    } else {
        crate::dialogue::short_uuid_label_from_raw(&m.author_label)
    };
    crate::dialogue::ellipsize(&flatten(&label), 24)
}

/// Trailing punctuation after the author header. The maintainer asked
/// for exactly `Alice (24 hour time):` newline body (2026-08-16), so
/// the colon shipped in r5. In r6 the time moved out of the header
/// into the footer below the bubble (ISSUES r6 row 20a, section 2 of
/// the approved mockup: the header is now just "Alice:"), but the
/// colon itself is unchanged.
///
/// The original design note argued for empty here, on the grounds
/// that a colon is the shape of an inline text prefix and so is the
/// shape a hostile body imitates. That argument is about a third,
/// weakest cue: what actually makes the header unforgeable is that it
/// is drawn outside the bubble border in Bold while a body can only
/// ever draw Regular glyphs inside it (ISSUES r5 row 15, proved live
/// in ignore/tmp-r5/r5-06-spoof-attempt.png). Flip this back to "" if
/// the colon ever reads as noise; it is one token and nothing else
/// depends on it.
const AUTHOR_HEADER_SUFFIX: &str = ":";

/// Pixel budget for the author header line: the 268 px bubble width
/// minus 2 * 4 px bubble margin (ignore/notes-r5-author-identity.md
/// section 3, width budget).
const HEADER_PX_BUDGET: usize = 260;

/// Pixel advance of `s` in GlyphStyle::Bold, using the same glyph
/// resolution the typesetter uses (blitstr2::style_glyph, kern
/// included). Used to fit the author header to the 260 px text column
/// instead of guessing a character count: Bold advances range from
/// 2 px ('i') to 11 px ('w').
fn bold_px(s: &str) -> usize {
    s.chars()
        .map(|c| {
            let g = blitstr2::style_glyph(locales::LANG, c, &blitstr2::GlyphStyle::Bold);
            g.wide as usize + g.kern as usize
        })
        .sum()
}

/// Truncate `name` to the widest prefix such that bold_px(name) plus
/// bold_px(suffix) fits HEADER_PX_BUDGET, appending an ellipsis when
/// anything was dropped.
fn fit_bold(name: &str, suffix: &str) -> String {
    let budget = HEADER_PX_BUDGET.saturating_sub(bold_px(suffix));
    if bold_px(name) <= budget {
        return name.to_string();
    }
    let budget = budget.saturating_sub(bold_px("\u{2026}"));
    let mut out = String::new();
    let mut used = 0usize;
    for c in name.chars() {
        let g = blitstr2::style_glyph(locales::LANG, c, &blitstr2::GlyphStyle::Bold);
        let w = g.wide as usize + g.kern as usize;
        if used + w > budget {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('\u{2026}');
    out
}

/// Round a raw local-minus-utc millisecond difference to whole
/// minutes (real zones are whole minutes; div_euclid floors correctly
/// for negative offsets, unlike truncating division) and reject
/// anything past +/- 14 h plus a minute, the largest real UTC offset.
/// The guard catches a half-configured hosted image where the
/// utc_offset was set but does not share a base with the host clock.
fn local_offset_ms_from(local_ms: i64, utc_ms: i64) -> Option<i64> {
    let raw = local_ms - utc_ms;
    let off = (raw + 30_000).div_euclid(60_000) * 60_000;
    if off.abs() > 14 * 3_600_000 + 60_000 { None } else { Some(off) }
}

/// Civil date from days since the Unix epoch (Howard Hinnant's
/// civil_from_days, integer only: the rv32 target has no FPU and no
/// chrono). Returns (year, month, day).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The header's time text: "14:32", "14:32Z", "08-13 14:32",
/// "08-13 14:32Z". Always 24 hour, zero padded. The "MM-DD " prefix
/// appears only when the message's local calendar date differs from
/// today's local calendar date; the ISO 8601 "Z" designator appears
/// whenever the rendered time IS UTC, which covers both an unknown
/// offset (we fall back to UTC) and a known offset of zero (the
/// device is deliberately kept at UTC). It disappears only when a
/// real non-zero local offset has been applied.
/// `now_ms` is the current UTC ms, used only to decide whether the
/// message falls on today's local date.
fn header_time(msg_ms: u64, now_ms: u64, offset_ms: Option<i64>) -> String {
    let off = offset_ms.unwrap_or(0);
    let shifted = msg_ms as i64 + off;
    let day = shifted.div_euclid(86_400_000);
    let ms_of_day = shifted.rem_euclid(86_400_000);
    let hh = ms_of_day / 3_600_000;
    let mm = (ms_of_day % 3_600_000) / 60_000;
    let today = (now_ms as i64 + off).div_euclid(86_400_000);
    let mut out = String::new();
    if day != today {
        let (_year, month, dom) = civil_from_days(day);
        out.push_str(&format!("{:02}-{:02} ", month, dom));
    }
    out.push_str(&format!("{:02}:{:02}", hh, mm));
    // Z means "this clock reading is UTC", not "we failed to learn an
    // offset" (ISSUES r9 row 43). Both cases display UTC: an unknown
    // offset falls back to it, and a known offset of zero IS it. Once
    // the device clock is initialised and kept at UTC, as the
    // maintainer asked, the offset becomes Some(0), and keying the
    // suffix on is_none() would have silently dropped the Z and made
    // the help modal ("all times show UTC with a trailing Z") a lie.
    if off == 0 {
        out.push('Z');
    }
    out
}

/// The author header for an incoming bubble: "Alice:" (ISSUES r6 row
/// 20a). The time that used to live here moved to the footer below
/// the bubble (see `footer_time`, `row_for`); the header is now just
/// the fitted name plus `AUTHOR_HEADER_SUFFIX`. The name comes from
/// author_display (the r4 preference chain: resolved contact/profile
/// label, then username hint, then short uuid), never from m.body,
/// and is fitted to the Bold pixel budget. Rendered by libs/chat as a
/// Bold TextView above the bubble, outside its border, which is what
/// makes it unforgeable from body text (ISSUES r5 row 15;
/// ignore/notes-r5-author-identity.md section 4).
fn author_header(m: &ThreadMessage, store: &MessageStore) -> String {
    format!("{}{}", fit_bold(&author_display(m, store), AUTHOR_HEADER_SUFFIX), AUTHOR_HEADER_SUFFIX)
}

/// The footer's time text: "14:32", or "14:32Z" when the local UTC
/// offset is unknown (ISSUES r6 row 20b). Always 24 hour, zero
/// padded, exactly `header_time`'s time formatting minus the "MM-DD "
/// date prefix: dates are now separators (row 21), so the footer
/// never needs a "today" comparison and takes no `now_ms`.
fn footer_time(msg_ms: u64, offset_ms: Option<i64>) -> String {
    let off = offset_ms.unwrap_or(0);
    let ms_of_day = (msg_ms as i64 + off).rem_euclid(86_400_000);
    let hh = ms_of_day / 3_600_000;
    let mm = (ms_of_day % 3_600_000) / 60_000;
    let mut out = format!("{:02}:{:02}", hh, mm);
    // Z means "this clock reading is UTC", not "we failed to learn an
    // offset" (ISSUES r9 row 43). Both cases display UTC: an unknown
    // offset falls back to it, and a known offset of zero IS it. Once
    // the device clock is initialised and kept at UTC, as the
    // maintainer asked, the offset becomes Some(0), and keying the
    // suffix on is_none() would have silently dropped the Z and made
    // the help modal ("all times show UTC with a trailing Z") a lie.
    if off == 0 {
        out.push('Z');
    }
    out
}

/// The delivery-mark glyphs for an outgoing row's send state (ISSUES
/// r6 row 20b), replacing the words that used to be baked into the
/// bubble body: no glyph while sending, one U+2714 once the Signal
/// server accepts the send, two once the peer's device acknowledges
/// it. U+2714 exists only in the emoji font (libs/blitstr2/src/fonts/
/// emoji.rs, 16 px, codepoint 0x02714) and reaches the screen through
/// the normal style fallback chain; there is no light or small
/// checkmark, and a lone glyph for failure is what caused a
/// three-round misunderstanding (ISSUES r4 rows 5/6), so failure keeps
/// the word "not sent" beside U+274C rather than shipping a glyph
/// alone.
fn status_marks(status: SendStatus) -> &'static str {
    match status {
        SendStatus::Pending => "",
        SendStatus::Sent => "\u{2714}",
        SendStatus::Delivered => "\u{2714}\u{2714}",
        SendStatus::Failed => "\u{274C} not sent",
    }
}

/// The footer text for an outgoing row: the 24-hour send time, plus a
/// space and the mark glyphs once the state carries one (ISSUES r6
/// row 20b). `sending` has no mark, so its footer is the bare time.
fn outgoing_footer(m: &ThreadMessage, offset_ms: Option<i64>) -> String {
    let time = footer_time(m.timestamp, offset_ms);
    let marks = status_marks(m.status);
    if marks.is_empty() { time } else { format!("{} {}", time, marks) }
}

/// One rendered thread row: (author_key, timestamp, header, text,
/// footer), the tuple `row_for` builds and the thread views post.
type ThreadRow = (String, u64, Option<String>, String, Option<String>);

/// One post row for the current thread view: (author_key, timestamp,
/// header, text, footer). The status word that used to be baked into
/// outgoing text moved out of the bubble entirely in r6: the bubble
/// now carries the message text alone, and the send time plus mark
/// glyphs ride in the footer element, which libs/chat draws as a
/// separate Regular TextView below the bubble, outside its border,
/// aligned to the same side as the bubble (ISSUES r6 row 20b).
/// Rendered, outgoing:
///
///                +----------------------+
///                | Ping heard, pong     |
///                +----------------------+
///                             14:33 ✔✔
///
/// An incoming row's text is the body ALONE: the author name rides in
/// the header element above the bubble (ISSUES r5 row 15, unchanged),
/// now just "Alice:" with the time moved to the footer below (row
/// 20a). Rendered:
///
///   Alice:                 <- Bold chrome, outside the border
///   +--------------------+
///   | Pong heard. send   |
///   | and receive work.  |
///   +--------------------+
///   14:32
///
/// The tuple's author element stays the raw `author_label` (or
/// "You"): it is the identity libs/chat uses for right-alignment and
/// for the author-plus-timestamp dedup that `repost_row` relies on,
/// not a rendered string.
fn row_for(m: &ThreadMessage, store: &MessageStore, offset_ms: Option<i64>) -> ThreadRow {
    if m.outgoing {
        ("You".to_string(), m.timestamp, None, m.body.clone(), Some(outgoing_footer(m, offset_ms)))
    } else {
        (
            m.author_label.clone(),
            m.timestamp,
            Some(author_header(m, store)),
            m.body.clone(),
            Some(footer_time(m.timestamp, offset_ms)),
        )
    }
}

/// Wave-3 verification log for a thread-row post: the composed
/// string with no-break spaces and the newline unescaped so the
/// hosted log greps as plain ASCII (ignore/notes-r4-marks.md
/// section 6, item 6). Info level, stays in the build. Extended with
/// the r5 header element (empty for outgoing rows) and the r6 footer
/// element (empty only when the post carries neither a time nor a
/// mark, which never happens for a real message row).
fn log_thread_render(uuid: Uuid, ts: u64, header: Option<&str>, text: &str, footer: Option<&str>) {
    log::info!(
        "sigchat/render: thread uuid={} ts={} header=\"{}\" text=\"{}\" footer=\"{}\"",
        presage_store_pddb::log_id(&uuid.to_string()),
        ts,
        header.unwrap_or("").replace('\u{a0}', " ").replace('\n', "\\n"),
        text.replace('\u{a0}', " ").replace('\n', "\\n"),
        footer.unwrap_or("").replace('\u{a0}', " ").replace('\n', "\\n"),
    );
}

/// True when `ts` (interpreted with `offset_ms`, matching every other
/// local-date computation in this module) opens a new local calendar
/// date relative to `prev_ts`: the thread's message immediately
/// before it, if any. `None` (no earlier message) always starts a new
/// date, so the very first row in a thread always gets a separator
/// (ISSUES r6 row 21).
fn starts_new_date(ts: u64, prev_ts: Option<u64>, offset_ms: Option<i64>) -> bool {
    match prev_ts {
        None => true,
        Some(prev) => local_day(ts, offset_ms) != local_day(prev, offset_ms),
    }
}

/// Days since the Unix epoch for `ts_ms`, shifted by `offset_ms`
/// (`None` is UTC, i.e. offset 0): the same local-date derivation
/// `header_time`'s "MM-DD" prefix used, reused here for date
/// separators (ISSUES r6 row 21) so both features agree on what day a
/// message falls on. UTC when the offset is unknown, consistent with
/// the header/footer "Z" suffix convention.
fn local_day(ts_ms: u64, offset_ms: Option<i64>) -> i64 {
    (ts_ms as i64 + offset_ms.unwrap_or(0)).div_euclid(86_400_000)
}

/// The date-separator text: "2026-08-15" (ISSUES r6 row 21), the
/// local calendar date of `ts_ms` via the same offset logic
/// `footer_time`/`local_day` use.
fn date_separator_text(ts_ms: u64, offset_ms: Option<i64>) -> String {
    let (y, mo, d) = civil_from_days(local_day(ts_ms, offset_ms));
    format!("{:04}-{:02}-{:02}", y, mo, d)
}

/// Reserved author key for system rows injected into a thread's post
/// list rather than sourced from a real message: date separators and
/// the message-request instruction bar (ISSUES r6 rows 21/22), plus
/// the pre-existing group-chat notice. `center` is a per-post flag,
/// not an author flag (libs/chat dialogue/post.rs), so sharing this
/// key does not make the group-chat notice centered too.
const SYSTEM_AUTHOR: &str = "sigchat";

/// `rows` in the order libs/chat will draw them: ascending timestamp,
/// equal timestamps left in arrival order, which is where `post_add`
/// puts them too. `Dialogue::post_add` files every post by timestamp
/// (xous-core libs/chat/src/dialogue.rs), while
/// `MessageStore::thread_messages` and the message-request buffer
/// both yield arrival order, and the two disagree whenever a message
/// reaches us out of timestamp order: an incoming row carries the
/// sender's clock, an envelope can queue on the server, a sync-sent
/// transcript from the phone arrives long after it was written. The
/// separator below is anchored one millisecond before
/// the row that opened the date, so a walk in arrival order anchors
/// it on the wrong row and `post_add` then files it in the middle of
/// the thread instead of at its top. `show_overview` sorts its rows
/// before posting for the same reason.
fn rows_in_draw_order(mut rows: Vec<ThreadRow>) -> Vec<ThreadRow> {
    rows.sort_by_key(|row| row.1);
    rows
}

/// Emit one thread row, first emitting a centered date-separator row
/// when `ts` opens a new local calendar date relative to `prev_ts`
/// (`starts_new_date`, ISSUES r6 row 21). The separator is an
/// ordinary post at `ts.saturating_sub(1)` under `SYSTEM_AUTHOR`,
/// `center: true` (implemented as a post the way the message-request
/// instruction bar already is, not as a special case inside the
/// message loop, so it survives every re-render the same way any
/// other post does), which sorts it immediately before the message
/// that opened the new date. Returns `ts`, threaded through the
/// caller's loop as the next call's `prev_ts`.
fn post_row_with_date_separator(
    sigchat: &SigChat,
    uuid: Uuid,
    prev_ts: Option<u64>,
    ts: u64,
    offset_ms: Option<i64>,
    author: &str,
    header: Option<&str>,
    text: &str,
    footer: Option<&str>,
) -> u64 {
    if starts_new_date(ts, prev_ts, offset_ms) {
        let sep_ts = ts.saturating_sub(1);
        let sep_text = date_separator_text(ts, offset_ms);
        log_thread_render(uuid, sep_ts, None, &sep_text, None);
        sigchat.post_add_full(SYSTEM_AUTHOR, sep_ts, &sep_text, None, None, true);
    }
    log_thread_render(uuid, ts, header, text, footer);
    sigchat.post_add_full(author, ts, text, header, footer, false);
    ts
}

/// Wave-3 verification log for every send-state change, the single
/// line the mechanical check greps (ignore/notes-r4-marks.md
/// section 6, item 5). One per transition: status is one of
/// sending / sent / delivered / not-sent, cause is one of
/// compose / SendComplete / DeliveryReceipt / SendError.
fn log_mark(ts: u64, peer: Option<Uuid>, status: &str, cause: &str) {
    log::info!(
        "sigchat/mark: ts={} peer={} status={} cause={}",
        ts,
        peer.map(|u| presage_store_pddb::log_id(&u.to_string())).unwrap_or_else(|| "?".to_string()),
        status,
        cause,
    );
}

/// The dropped-event guard from the same spec (item 7): a worker
/// event named a timestamp we hold no outgoing row for.
fn log_mark_dropped(ts: u64, status: &str) {
    log::info!("sigchat/mark: ts={} DROPPED status={} reason=no-matching-row", ts, status);
}

/// The chat-side pddb key for a thread. App-chosen string; for mock
/// data the uuid hex. Real hydrated threads will switch to the
/// presage thread-descriptor sha256 hex so the chat key equals the
/// store dict suffix.
fn thread_key(uuid: &Uuid) -> String { format!("{}", uuid.simple()) }

/// Switch the chat view to one thread: DialogueSet with the explicit
/// key, one PostAdd per row, one redraw. Never DialogueSave; the
/// presage store is the persistent copy (mtxchat's shipped pattern).
fn open_thread(app: &mut AppStub, sigchat: &SigChat, uuid: Uuid) {
    app.clear_stale_hint();
    if app.reqs.is_pending(uuid) {
        // A Pending message request opens into the request view:
        // the buffered messages plus the instruction bar, never the
        // normal thread (ignore/plan-message-requests.md section 3;
        // reading a request is allowed and leaks nothing, plan 1.2).
        open_pending_thread(app, sigchat, uuid);
        return;
    }
    app.store.mark_thread_read(uuid);
    sigchat.set_post_style(chat::GlyphStyle::Regular, true);
    sigchat.dialogue_set(Some(&thread_key(&uuid)));
    // Own messages sit on the right, the other party on the left.
    sigchat.author_right_align("You");
    // copied out of app before the closure so the borrow checker is
    // happy about the &app.store capture
    let offset_ms = app.tz_offset_ms;
    let rows = rows_in_draw_order(
        app.store.thread_messages(uuid).map(|m| row_for(m, &app.store, offset_ms)).collect(),
    );
    // A centered date separator (ISSUES r6 row 21) is inserted before
    // the first row of each new local date, implemented as an extra
    // post rather than a special case here, so it survives re-render
    // the same way any other post does.
    let mut prev_ts: Option<u64> = None;
    for (author, ts, header, text, footer) in rows {
        prev_ts = Some(post_row_with_date_separator(
            sigchat,
            uuid,
            prev_ts,
            ts,
            offset_ms,
            &author,
            header.as_deref(),
            &text,
            footer.as_deref(),
        ));
    }
    if app.store.is_group_thread(uuid) {
        sigchat.post_add(SYSTEM_AUTHOR, unix_now_ms(), "[group chat: reply not supported yet]");
    }
    app.screen = Screen::Thread { uuid };
    app.render(sigchat);
}

/// The instruction bar shown at the bottom of a Pending thread
/// (plan section 3's wording, fitted to the bubble text budget:
/// every line is at most 38 characters and stays under the 260 px
/// Regular-glyph column, pinned by
/// `instruction_bar_lines_fit_the_bubble_budget`). The
/// profile-sharing line is correct copy: presage attaches the
/// account profile key to every 1:1 send
/// (ignore/notes-msgreq-protocol.md Q7), so the reply that follows
/// an accept is what makes the name visible.
const MSGREQ_INSTRUCTION_BAR: &str = "New contact. Not yet in your contacts.\n\
RIGHT: accept  DOWN: delete  UP: info\n\
Accepting shares your name and profile\n\
photo with this sender.";

/// Post timestamp for the instruction bar: u64::MAX so the bar
/// always sorts after every real message (the Dialogue orders posts
/// by timestamp ascending) and every re-render replaces the same
/// post (author plus timestamp match) instead of stacking bars.
const MSGREQ_BAR_TS: u64 = u64::MAX;

/// The DOWN confirmation on a Pending thread (plan section 7,
/// decision 1): a yes/no on the block half; either answer deletes
/// the request.
const MSGREQ_DELETE_CONFIRM: &str =
    "This message request will be\ndeleted either way.\n\nAlso block this sender?";

/// The Not Implemented notice for the block half (plan decisions 1
/// and 2: Delete semantics ship, the Block backend does not).
const MSGREQ_BLOCK_NOT_IMPLEMENTED: &str = "Blocking is not implemented yet.\n\
The request was deleted, but the\n\
sender is not blocked and can\n\
send a new request later.";

/// The Pending-thread view (plan 4.4): the buffered messages,
/// rendered with the same row shape as a normal thread but sourced
/// from the pending buffer (they are deliberately not in
/// `MessageStore` yet), then the instruction bar as a system post,
/// the group-notice precedent. No `mark_thread_read`: nothing is in
/// the store to mark, and local read state on a request emits
/// nothing either way (plan decision 5).
fn open_pending_thread(app: &mut AppStub, sigchat: &SigChat, uuid: Uuid) {
    sigchat.set_post_style(chat::GlyphStyle::Regular, true);
    sigchat.dialogue_set(Some(&thread_key(&uuid)));
    sigchat.author_right_align("You");
    let offset_ms = app.tz_offset_ms;
    let rows = rows_in_draw_order(
        app.reqs
            .pending(uuid)
            .map(|p| {
                p.msgs.iter().map(|pm| row_for(&pm.to_thread_message(uuid), &app.store, offset_ms)).collect()
            })
            .unwrap_or_default(),
    );
    // Date separators here too (ISSUES r6 row 21 covers the
    // pending-request view as well as an accepted thread).
    let mut prev_ts: Option<u64> = None;
    for (author, ts, header, text, footer) in rows {
        prev_ts = Some(post_row_with_date_separator(
            sigchat,
            uuid,
            prev_ts,
            ts,
            offset_ms,
            &author,
            header.as_deref(),
            &text,
            footer.as_deref(),
        ));
    }
    // The message-request instruction bar is centered and boxless
    // (ISSUES r6 row 22), the same centered rendering the date
    // separator uses; the wording is unchanged.
    sigchat.post_add_full(SYSTEM_AUTHOR, MSGREQ_BAR_TS, MSGREQ_INSTRUCTION_BAR, None, None, true);
    app.screen = Screen::Thread { uuid };
    app.render(sigchat);
}

/// Flip a thread to Accepted and drain its pending buffer into the
/// store, arrival order. Shared by the three accept paths: dpad
/// RIGHT, a compose into the Pending thread (decision 6, send is an
/// implicit accept), and a sync-sent transcript (the user accepted
/// or replied on the phone). The Accepted byte persists before the
/// drain (msgreq::RequestStore::accept), so a crash between the two
/// leaves the safe state.
fn msgreq_accept_into_store(app: &mut AppStub, uuid: Uuid, cause: &str) {
    let drained = app.reqs.accept(uuid);
    log::info!(
        "sigchat/msgreq: uuid={} state=accepted cause={} drained={}",
        presage_store_pddb::log_id(&uuid.to_string()),
        cause,
        drained.len(),
    );
    for pm in drained {
        app.store.push_incoming(uuid, pm.author_label, pm.body, pm.timestamp, pm.group);
    }
}

/// DOWN on a Pending thread: the also-block confirm (plan section
/// 7, decision 1). Either real answer deletes the request (Delete
/// semantics, decision 2: no blocklist, the sender can request
/// again later); yes additionally raises the Not Implemented notice
/// for the block half. A modal machinery failure deletes nothing.
fn msgreq_delete_confirm(app: &mut AppStub, sigchat: &SigChat, uuid: Uuid) {
    match sigchat.confirm_yes_no(MSGREQ_DELETE_CONFIRM) {
        Some(also_block) => {
            app.reqs.reject(uuid);
            log::info!(
                "sigchat/msgreq: uuid={} state=rejected cause=dpad-down also_block={}",
                presage_store_pddb::log_id(&uuid.to_string()),
                also_block,
            );
            if also_block {
                sigchat.notify(MSGREQ_BLOCK_NOT_IMPLEMENTED);
            }
            // The request left the pending list; back to the
            // overview, which no longer shows its row.
            show_overview(app, sigchat);
        }
        None => log::warn!("sigchat/msgreq: delete confirm modal failed; request kept"),
    }
}

/// UP on a Pending thread: requester info via a notify modal, the
/// facts sigchat can actually surface today (plan 4.4): the thread
/// uuid (the sender's ACI for a 1:1), phone and typed username when
/// known, the honest message count, and the first-contact time.
fn msgreq_show_info(app: &AppStub, sigchat: &SigChat, uuid: Uuid) {
    let Some(p) = app.reqs.pending(uuid) else { return };
    let text = msgreq_info_text(
        &uuid.to_string(),
        p.phone.as_deref(),
        app.store.peer_username(uuid),
        p.total_seen,
        &header_time(p.first_contact_ms, unix_now_ms(), app.tz_offset_ms),
    );
    sigchat.notify(&text);
}

/// Pure text builder behind [`msgreq_show_info`], split out so the
/// exact modal copy is unit-testable.
fn msgreq_info_text(
    uuid: &str,
    phone: Option<&str>,
    username: Option<&str>,
    count: u32,
    first_contact: &str,
) -> String {
    format!(
        "Message request\n\nuuid/aci: {}\nphone: {}\nusername: {}\nmessages: {}\nfirst contact: {}",
        uuid,
        phone.unwrap_or("(unknown)"),
        username.unwrap_or("(unknown)"),
        count,
        first_contact,
    )
}

/// Best display label for a request row: the recorded thread title
/// (a resolved group name), else a resolved author label from the
/// buffered messages, else the typed-username hint, else the short
/// uuid fallback. Mirrors author_display's chain with the thread
/// title on top, since a request's messages are not in the store
/// and `dialogues()` cannot label it.
fn request_display_name(store: &MessageStore, uuid: Uuid, p: &msgreq::PendingRequest) -> String {
    if let Some(t) = store.thread_title(uuid) {
        return t.to_string();
    }
    if let Some(m) = p.msgs.first() {
        if !crate::dialogue::looks_like_raw_uuid(&m.author_label) {
            return m.author_label.clone();
        }
    }
    if let Some(hint) = store.peer_username(uuid) {
        return hint.to_string();
    }
    match p.msgs.first() {
        Some(m) => crate::dialogue::short_uuid_label_from_raw(&m.author_label),
        None => {
            let prefix: String = uuid.simple().to_string().chars().take(8).collect();
            format!("uuid:{}", prefix)
        }
    }
}

/// Re-post one outgoing row after its status changed. PostAdd with a
/// matching author and timestamp replaces the existing post in the
/// Dialogue (libs/chat dialogue.rs:108-127), so the footer's mark
/// glyphs update in place (ISSUES r6 row 20b; the status word no
/// longer lives in the bubble body, so the body never repaints here).
/// No date-separator bookkeeping: the row already has one from its
/// first render, and a status change never moves it to a new day.
fn repost_row(app: &AppStub, sigchat: &SigChat, timestamp: u64) {
    if let Screen::Thread { uuid } = app.screen {
        if let Some(m) = app.store.thread_messages(uuid).find(|m| m.timestamp == timestamp) {
            let (author, ts, header, text, footer) = row_for(m, &app.store, app.tz_offset_ms);
            log_thread_render(uuid, ts, header.as_deref(), &text, footer.as_deref());
            sigchat.post_add_full(&author, ts, &text, header.as_deref(), footer.as_deref(), false);
            sigchat.redraw();
        }
    }
}

/// The Typesetter drops spaces at the start of a rendered line and
/// advances them 7 px against the 8 px monospace glyphs, so terminal
/// screens pad with no-break spaces instead: same 8 px advance, never
/// collapsed (the mono font covers U+00A0).
fn nbsp(s: &str) -> String { s.replace(' ', "\u{a0}") }

/// Collapse embedded whitespace (multiline message bodies
/// especially) to single spaces, so a grid row stays one row.
fn flatten(s: &str) -> String { s.split_whitespace().collect::<Vec<_>>().join(" ") }

/// Truncate to `width` columns with an ellipsis, or pad out with
/// no-break spaces, so fused monospace rows keep their columns.
fn fit(s: &str, width: usize) -> String {
    let count = s.chars().count();
    if count > width {
        let mut out: String = s.chars().take(width.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        let mut out = s.to_string();
        out.extend(std::iter::repeat('\u{a0}').take(width - count));
        out
    }
}

/// Right-align within `width` columns by front-padding.
fn fit_right(s: &str, width: usize) -> String {
    let count = s.chars().count();
    if count >= width {
        return fit(s, width);
    }
    let mut out: String = std::iter::repeat('\u{a0}').take(width - count).collect();
    out.push_str(s);
    out
}

/// The overview row's second line, pre-nbsp: two spaces of indent,
/// the send-state word in a 10-column field (outgoing rows), the
/// snippet, the unread badge right-aligned in 5.
///
///     line2 = "  " + fit(label, 10) + fit(snippet, 21) + fit_right(badge, 5)
///
/// 2 + 10 + 21 + 5 = 38 columns, the measured budget (see
/// [`overview_row`]). Incoming rows get ten no-break spaces in the
/// label field. The old `"> "` outgoing-snippet prefix is gone: the
/// label already says the row is outgoing, and at 1 bpp the chevron
/// read as a third tick beside `vv` — the "vvv" of ISSUES r4 row 5
/// (ignore/notes-r4-marks.md sections 2.4 and 5.2). Split from
/// [`overview_row`] so `show_overview` can log the plain-ASCII form
/// for wave-3 verification and tests can pin the layout.
fn overview_line2(d: &crate::dialogue::DialogueSummary) -> String {
    let label = if d.last_msg_outgoing { status_label(d.last_msg_status) } else { "" };
    let snippet = flatten(&d.last_msg_snippet);
    let badge = if d.unread_count > 0 { format!("({})", d.unread_count.min(99)) } else { String::new() };
    format!("  {}{}{}", fit(label, 10), fit(&snippet, 21), fit_right(&badge, 5))
}

/// One two-line overview row, in the shape Signal clients and the
/// BlackBerry-era lists share: flag column, name, relative time,
/// then the send-state word, snippet and unread badge.
///
///   *#pre                          2h
///     delivered see you there    (3)
///
/// 38 columns of 8 px monospace = 304 px after the 8 px left margin,
/// inside the 320 px extent of a full-width post (the measured
/// budget; ignore/notes-r4-marks.md section 5.2). Spaces become
/// no-break spaces so the fused line neither wraps nor loses its
/// columns.
fn overview_row(d: &crate::dialogue::DialogueSummary, now_ms: u64) -> String {
    let flag = if d.unread_count > 0 { "*" } else { " " };
    let display = flatten(&d.display_name);
    let name = if d.is_group { format!("#{}", display) } else { display };
    let line1 = format!(
        "{}{}{}",
        flag,
        fit(&name, 28),
        fit_right(&crate::dialogue::brief_relative(d.last_msg_ts, now_ms), 9)
    );
    nbsp(&format!("{}\n{}", line1, overview_line2(d)))
}

/// One two-line overview row for a Pending message request (plan
/// section 4.3): the same 38-column shape as [`overview_row`], with
/// `?` in the flag column instead of `*`, the word `request` in the
/// field where an outgoing row shows its send-state word, the first
/// buffered message as the snippet, and the honest received count
/// as the badge, so a request cannot be mistaken for an ordinary
/// unread chat at a glance.
///
///   ?uuid:caa0817c                 2m
///     request   hey, meet at 6    (2)
fn request_overview_row(name: &str, p: &msgreq::PendingRequest, now_ms: u64) -> String {
    let line1 = format!(
        "?{}{}",
        fit(&flatten(name), 28),
        fit_right(&crate::dialogue::brief_relative(p.last_ts(), now_ms), 9)
    );
    let snippet = p.msgs.first().map(|m| flatten(&m.body)).unwrap_or_default();
    let badge = format!("({})", p.total_seen.min(99));
    let line2 = format!("  {}{}{}", fit("request", 10), fit(&snippet, 21), fit_right(&badge, 5));
    nbsp(&format!("{}\n{}", line1, line2))
}

/// Author for the overview's own housekeeping post (the empty-state
/// "No conversations yet" message): never a conversation, so
/// distinct from author "overview" used for conversation rows.
const OVERVIEW_META_AUTHOR: &str = "sigchat";

/// Build (or rebuild) the conversation overview as the current
/// Dialogue and make it the home surface: one full-width monospace
/// row per conversation, oldest activity first so the newest sits at
/// the bottom, and the chat server's selection border is the list
/// cursor. The app title is not a header post here; it lives in the
/// status line (see render and status_base_text), so post index i is
/// exactly overview_uuids[i]. Never DialogueSave; the overview is
/// display-only state.
fn show_overview(app: &mut AppStub, sigchat: &SigChat) {
    app.clear_stale_hint();
    sigchat.set_post_style(chat::GlyphStyle::Monospace, false);
    sigchat.dialogue_set(Some("overview"));
    app.overview_uuids.clear();
    app.overview_sel = None;
    let now_ms = unix_now_ms();
    // One (uuid, activity, row) per conversation, plus one per
    // Pending message request. Request rows interleave with normal
    // dialogues by recency, no pinning (plan section 7, decision 4).
    let mut rows: Vec<(Uuid, u64, String)> = app
        .store
        .dialogues()
        .iter()
        .map(|d| (d.uuid, d.last_msg_ts, overview_row(d, now_ms)))
        .collect();
    for (uuid, p) in app.reqs.pending_threads() {
        let name = request_display_name(&app.store, uuid, p);
        rows.push((uuid, p.last_ts(), request_overview_row(&name, p, now_ms)));
    }
    // Oldest activity first so the newest sits at the bottom, the
    // pre-request ordering (summaries were newest-first, reversed).
    rows.sort_by_key(|&(_, ts, _)| ts);
    if rows.is_empty() {
        sigchat.post_add(
            OVERVIEW_META_AUTHOR,
            unix_now_ms(),
            "No conversations yet. F1: account and linking. F3: new message. F4: help and message states.",
        );
    }
    // Post timestamps are 1-based row index (1, 2, 3, ...): ordering
    // is exactly the vec order, and rows never collide into
    // post_add's replace path the way equal last-message times
    // could. Ordering-only values; post indices are still 0-based.
    for (i, (uuid, _ts, text)) in rows.into_iter().enumerate() {
        app.overview_uuids.push(uuid);
        sigchat.post_add("overview", (i + 1) as u64, &text);
    }
    // Wave-3 verification log, one line per conversation row: the
    // plain-ASCII line 2 (ignore/notes-r4-marks.md section 6, item 6).
    for d in app.store.dialogues() {
        log::info!(
            "sigchat/render: overview uuid={} line2=\"{}\"",
            presage_store_pddb::log_id(&d.uuid.to_string()),
            overview_line2(d).replace('\u{a0}', " "),
        );
    }
    // Same, one line per request row (ISSUES r5 row 16 live proof).
    for (uuid, p) in app.reqs.pending_threads() {
        log::info!(
            "sigchat/render: overview request uuid={} buffered={} total_seen={}",
            presage_store_pddb::log_id(&uuid.to_string()),
            p.msgs.len(),
            p.total_seen,
        );
    }
    app.screen = Screen::Home;
    app.render(sigchat);
}

/// Pure clamping step behind overview_move, mirroring libs/chat
/// ui.rs:451-481 (post_select) over the 0-based post range, where
/// index 0 is the oldest conversation and `last` is the index of the
/// newest (== overview_uuids.len() - 1; posts and uuids share
/// indices). Split out from overview_move so the clamp math is
/// testable without an AppStub.
fn overview_step(sel: Option<usize>, delta: isize, last: usize) -> usize {
    match (sel, delta) {
        (None, _) => last,
        (Some(s), d) if d < 0 => s.saturating_sub(1),
        (Some(s), _) => (s + 1).min(last),
    }
}

/// Move the overview selection mirror one step, following
/// post_select's clamping.
fn overview_move(app: &mut AppStub, delta: isize) {
    if app.overview_uuids.is_empty() {
        return;
    }
    app.overview_sel = Some(overview_step(app.overview_sel, delta, app.overview_uuids.len() - 1));
}

/// Resolve a 0-based overview post index (see overview_step) to a
/// conversation uuid: `None` for any index past the last
/// conversation, so a stale index can never resolve to a thread.
/// Split out from open_selected so the mapping is testable without
/// an AppStub.
fn overview_resolve(uuids: &[Uuid], idx: usize) -> Option<Uuid> {
    uuids.get(idx).copied()
}

/// Open the conversation under the overview cursor; with no cursor
/// yet, the newest row, matching where the first Up or Down lands.
fn open_selected(app: &mut AppStub, sigchat: &SigChat) {
    if app.overview_uuids.is_empty() {
        return;
    }
    let idx = app.overview_sel.unwrap_or(app.overview_uuids.len() - 1);
    if let Some(uuid) = overview_resolve(&app.overview_uuids, idx) {
        open_thread(app, sigchat, uuid);
    }
}

/// The ogre-figlet wordmark for the landing page. 34 columns at
/// 8 px monospace = 272 px, inside the 320 px full-width extent.
const BOOT_LOGO: &str = r"     _            _           _
 ___(_) __ _  ___| |__   __ _| |_
/ __| |/ _` |/ __| '_ \ / _` | __|
\__ \ | (_| | (__| | | | (_| | |_
|___/_|\__, |\___|_| |_|\__,_|\__|
       |___/";

/// Width of the boot log's rule and dot-leader lines.
const BOOT_RULE_COLS: usize = 32;

/// One boot-log line with a dot leader: "> pddb ......... mounted".
fn boot_line(label: &str, value: &str) -> String {
    let fixed = 2 + label.chars().count() + 2 + value.chars().count();
    let dots = BOOT_RULE_COLS.saturating_sub(fixed).max(2);
    format!("> {} {} {}", label, ".".repeat(dots), value)
}

/// A boot-log line that hangs under the one above it: same dot-leader
/// arithmetic as [`boot_line`], so the value still ends at
/// `BOOT_RULE_COLS`, but four spaces replace the "> " marker (ISSUES
/// r8 row 33, indent widened and the leader shortened to match in r9
/// row 35: at a 2-space indent "address" lined up directly under
/// "signal" and did not read as a child of the row above it).
///
/// The one visual promise this log makes is that every value ends in
/// the same column, which is what the padded leader buys. The
/// maintainer's sketch aligned the sub-line's LABEL under the parent
/// line's VALUE instead; that is a different promise, and on a 38
/// column row it does not fit (23 columns of indent plus "address"
/// plus a leader plus a 15 character host needs 47). Keeping the
/// right-hand rule and marking the child with a deeper indent says the
/// same thing in the space available.
fn boot_subline(label: &str, value: &str) -> String {
    let fixed = 4 + label.chars().count() + 2 + value.chars().count();
    let dots = BOOT_RULE_COLS.saturating_sub(fixed).max(2);
    format!("    {} {} {}", label, ".".repeat(dots), value)
}

/// The Signal service host shown on the boot screen.
///
/// This is a display copy of the host in `service_url` for
/// `SignalServers::Production`, which is
/// `https://chat.signal.org` [src libsignal-service-rs
/// configuration.rs:223-225, at the rev this workspace actually
/// pins: 96bcdf8, the checkout under
/// libsignal-service-rs-8df041e204b7fb53. Check the rev, not just
/// the file: there are four libsignal-service-rs checkouts on a
/// working box and the stale ones answer this question plausibly
/// but without authority]. It cannot be read back from the
/// library: `ServiceConfiguration::service_url` is private and
/// exposes no accessor, so the alternative to a constant here is no
/// address line at all. The dependency is pinned by Cargo.lock, so
/// this cannot drift without a deliberate dependency bump, and
/// `boot_address_line_matches_the_configured_service_host` pins the
/// pairing. If the connection path ever stops being
/// `SignalServers::Production` (ISSUES r8 row 32, deferred), this
/// constant must move with it or the boot screen becomes a lie.
const SIGNAL_SERVICE_HOST: &str = "chat.signal.org";

/// Append one post to the boot log. Only meaningful while the boot
/// screen owns the current Dialogue; callers guard on Screen::Boot.
fn boot_post(app: &mut AppStub, sigchat: &SigChat, text: &str) {
    app.boot_ts += 1;
    sigchat.post_add("boot", app.boot_ts, &nbsp(text));
}

/// Replace an already-posted boot-log line in place: PostAdd with a
/// matching author and timestamp overwrites the existing post
/// (libs/chat dialogue.rs post_add semantics) instead of appending a
/// new row, so the line's position in the log does not move.
fn boot_update(sigchat: &SigChat, ts: u64, text: &str) {
    sigchat.post_add("boot", ts, &nbsp(text));
}

/// The basis the pddb line names: the currently open basis, queried
/// straight from the running pddb service. The service is up on both
/// hosted and precursor by the time show_boot runs (SigChat::new
/// already connected and called try_mount), independent of whether
/// build_store chose the real or mock backend. Not yet mounted falls
/// back to the well known default basis name.
fn pddb_basis_name() -> String {
    pddb::Pddb::new().latest_basis().unwrap_or_else(|| pddb::PDDB_DEFAULT_SYSTEM_BASIS.to_string())
}

/// The pddb boot line. The basis name in the value slot is the mount
/// proof (ISSUES r4 #1): it appears only when build_store actually
/// mounted the real PDDB backend. Any other store, the mock fallback
/// after a failed mount or a build without pddb-real, renders
/// "not mounted" in the same slot.
fn boot_pddb_line(store_mounted: bool, basis: &str) -> String {
    if store_mounted { boot_line("pddb", basis) } else { boot_line("pddb", "not mounted") }
}

/// The landing page: wordmark, then a boot log that doubles as
/// honest status, each line posted when its init stage actually
/// completes. The pddb line and the signal status line (starting
/// "off") are known at this point; the worker's LinkComplete /
/// AccountInfo and ReceiveStarted events narrate the rest from
/// handle_worker_event, updating the servers line in place.
fn show_boot(app: &mut AppStub, sigchat: &SigChat, store_mounted: bool) {
    sigchat.set_post_style(chat::GlyphStyle::Monospace, false);
    sigchat.dialogue_set(Some("boot"));
    app.screen = Screen::Boot;
    app.boot_ts = 0;
    app.boot_account_ts = None;
    app.boot_device_ts = None;
    boot_post(app, sigchat, &format!("{}\n\n       signal for precursor", BOOT_LOGO));
    boot_post(
        app,
        sigchat,
        &format!("sigchat v{} :: betrusted\n{}", env!("CARGO_PKG_VERSION"), "-".repeat(BOOT_RULE_COLS)),
    );
    boot_post(app, sigchat, &boot_pddb_line(store_mounted, &pddb_basis_name()));
    boot_post(app, sigchat, &boot_line("signal status", "off"));
    app.boot_servers_ts = Some(app.boot_ts);
    // The address hangs under the status line as a child row (ISSUES
    // r8 row 33). It never changes state, so unlike the line above it
    // is posted once and never updated: the server is not
    // configurable yet (row 32, deferred).
    boot_post(app, sigchat, &boot_subline("address", SIGNAL_SERVICE_HOST));
    app.render(sigchat);
}

/// The boot log's closing block once everything is up. The signal
/// status line itself already moved to "connected" (boot_update, at
/// Event::ReceiveStarted) before this footer posts.
///
/// "conversation list", not "overview": the maintainer read "press
/// [enter] to open overview" back and asked what "overview" meant
/// (ISSUES r9 row 36). "overview" stays as the internal dialogue name
/// and function names (`show_overview`, `overview_step`, ...); this
/// is on-screen copy only, so it names the thing the user actually
/// sees next.
fn boot_ready(app: &mut AppStub, sigchat: &SigChat) {
    boot_post(
        app,
        sigchat,
        &format!("{}\npress [enter] to open the conversation list", "-".repeat(BOOT_RULE_COLS)),
    );
}

/// The boot log's account lines, shared by the LinkComplete and
/// AccountInfo resume paths. Each line posts once and then updates
/// in place: the account row reuses the timestamp of an earlier
/// "(not linked)" row when the unlinked probe printed one first, so
/// linking rewrites that row instead of appending a duplicate.
///
/// Number only, no username row: a linked device cannot learn its
/// own username with the vendored stack (no storage service client,
/// whoami carries no username field, no sync message defines one;
/// the full trace is ignore/notes-r4-username.md). Per that note, a
/// username line is added here only once a locally known, verified
/// value exists; today none can.
fn boot_account_lines(app: &mut AppStub, sigchat: &SigChat) {
    let phone = app.account_phone.clone().unwrap_or_else(|| "?".to_string());
    let device = app.account_device_name.clone().unwrap_or_else(|| "?".to_string());
    let account = boot_line("account", &phone);
    match app.boot_account_ts {
        Some(ts) => boot_update(sigchat, ts, &account),
        None => {
            boot_post(app, sigchat, &account);
            app.boot_account_ts = Some(app.boot_ts);
        }
    }
    let device_line = boot_line("device name", &device);
    match app.boot_device_ts {
        Some(ts) => boot_update(sigchat, ts, &device_line),
        None => {
            boot_post(app, sigchat, &device_line);
            app.boot_device_ts = Some(app.boot_ts);
        }
    }
}

/// Labels for the F1 account radio menu, in the exact order
/// `account_menu`'s match arms expect. Pulled into its own function
/// so the ordering is unit-testable without going through the GAM
/// (the radio call itself is not: it is a blocking round trip to the
/// live modals server, see `SigChat::radio`, lib.rs).
fn account_menu_labels() -> Vec<String> {
    [
        "Profile info",
        "Link new account",
        "Server address",
        "Switch Account (Plausible Deniability)",
        "Stranger danger",
        "Wipe and quit",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// The Switch Account entry's explanation (ISSUES r7 row 27): what
/// switching would do, why that is how the Xous PDDB provides
/// plausible deniability, and that it is not implemented yet. Not
/// wrapped to the 38-column help-modal budget: that budget is
/// specific to `show_help`'s chained modals, this is an ordinary
/// single notify like the other account-menu placeholders.
const SWITCH_ACCOUNT_TEXT: &str = "Switching accounts changes which PDDB basis sigchat uses. This is how the Xous PDDB provides plausible deniability: each basis holds its own account, hidden until unlocked with its own password. Not implemented yet. TODO.";

/// The Stranger danger entry's text (ISSUES r7 row 28), exact.
const STRANGER_DANGER_TEXT: &str = "This blocks all new account requests. TODO.";

/// The Server address entry's explanation (ISSUES r8 row 32). The
/// address is deliberately NOT editable yet, and the text says why in
/// the user's terms rather than ours.
///
/// The technical reason, for whoever implements it later: a Signal
/// "server" is not one URL. `SignalServers` is an enum whose two
/// values each expand into a six-field `ServiceConfiguration`
/// (service_url, storage_url, cdn_urls, certificate_authority,
/// unidentified_sender_trust_roots, zkgroup_server_public_params)
/// [src libsignal-service-rs configuration.rs:15-22, 63-66], so a
/// text box cannot express a self-hosted deployment. flatline
/// (github.com/mollyim/flatline-platform) is the real example: a fork
/// of Signal Server with the cloud dependencies removed. Stock
/// clients cannot be pointed at it at all, which is why that project
/// ships server-selection changes to Molly; see
/// ignore/notes-r8-flatline.md and ignore/plan-r8-server-address.md.
const SERVER_ADDRESS_TEXT: &str = "Server address\n\nNot implemented yet, planned. sigchat uses Signal's own servers today. Later it will be able to use a self-hosted server such as flatline, which needs more than an address: the device must also trust that server's certificate and keys. Changing servers will need a factory reset: the app restarts, all settings are wiped, and this device is delinked. TODO.";

/// F1: account and settings, one radio modal deep. Server change and
/// the basis switch are stubs; server change's intended shape is
/// named in the function-key proposal, the basis switch and stranger
/// danger are recorded in ignore/plan-message-requests.md (section 7
/// scope notes). Wipe and quit is real (ISSUES r7 row 29): see
/// `wipe_and_quit`.
fn account_menu(app: &mut AppStub, sigchat: &SigChat, cmd_tx: &Sender<Cmd>) {
    let labels = account_menu_labels();
    match sigchat.radio("Account and settings", &labels) {
        Some(0) => {
            sigchat.notify(&format!(
                "phone:  {}
device: {}
aci:    {}",
                app.account_phone.as_deref().unwrap_or("(not loaded)"),
                app.account_device_name.as_deref().unwrap_or("(not loaded)"),
                app.account_aci.as_deref().unwrap_or("(not loaded)"),
            ));
        }
        Some(1) => start_link(app, sigchat, cmd_tx),
        Some(2) => sigchat.notify(SERVER_ADDRESS_TEXT),
        // Switch Account (Plausible Deniability), formerly "Change
        // basis" (placeholder, ISSUES r7 row 27). Maintainer-clarified
        // contract (2026-08-15): the app always starts in the default
        // basis and either shows the account linked there or offers to
        // link; from BOTH the unlinked and linked states this entry
        // becomes an easy basis switcher to any basis, mirroring how
        // pddb itself handles bases (list, unlock a secret basis,
        // switch). Each basis carries its own account state, so a
        // working switcher subsumes the old "Second account" stub
        // (dropped, ISSUES r7 row 26): a second identity is just a
        // link performed inside another basis. Recorded as a Not
        // Implemented backlog item independent of message requests
        // (ignore/plan-message-requests.md section 7, decision 1, and
        // its scope note).
        Some(3) => sigchat.notify(SWITCH_ACCOUNT_TEXT),
        // Stranger danger (placeholder): a future toggle that
        // suppresses ALL incoming message requests from unknown
        // senders outright, no review queue, so spinning up many fake
        // accounts to flood the request list gains an attacker
        // nothing. It is the blunt companion to, and sits in front of,
        // the per-sender message-request gate in
        // ignore/plan-message-requests.md: with this on, a first-contact
        // thread (plan section 4.1) never reaches Pending (plan section
        // 4.2) at all, dropped before a request row is ever created.
        // Not implemented yet; this arm only notifies (ISSUES r7 row
        // 28 fixes the exact wording).
        Some(4) => sigchat.notify(STRANGER_DANGER_TEXT),
        Some(5) => wipe_and_quit(app, sigchat, cmd_tx),
        _ => {}
    }
}

/// F3: start a new conversation from a username or uuid, xas's
/// drive_new_chat brought onto the worker's Cmd::ResolveUsername;
/// the result lands in handle_username_resolve_result. Phone numbers
/// are refused the way xas refused them (no CDSI on rv32).
fn new_message(app: &mut AppStub, sigchat: &SigChat, cmd_tx: &Sender<Cmd>) {
    let input = match sigchat.text_modal("To: username (name.1234) or uuid", None) {
        Some(text) => text.trim().to_string(),
        None => return,
    };
    if input.is_empty() {
        return;
    }
    if let Ok(uuid) = Uuid::parse_str(&input) {
        // A thread the user creates via F3 is Accepted implicitly
        // (plan 4.1, decision 3). note_exempt never overrides an
        // existing Pending request, so typing a requester's uuid
        // still opens the request view.
        app.reqs.note_exempt(uuid, "f3-new-chat");
        open_thread(app, sigchat, uuid);
        return;
    }
    if input.contains('.') && !input.starts_with('+') {
        app.username_lookup_in_progress = true;
        app.username_lookup_pending = Some(input.clone());
        // Ongoing, not a toast: stays up across renders (and any
        // screen the user navigates to while it's in flight) until
        // handle_username_resolve_result clears it at the moment the
        // lookup actually completes (ISSUES r4 row 13).
        app.set_persistent_status("looking up username ...");
        app.render(sigchat);
        if cmd_tx.send_blocking(Cmd::ResolveUsername(input)).is_err() {
            app.username_lookup_in_progress = false;
            sigchat.notify("Worker unavailable.");
        }
    } else {
        sigchat.notify(
            "Phone numbers alone cannot start\na chat here yet. Use a username\nlike name.1234, or a uuid.",
        );
    }
}

/// The time/checkmark help modal's text (ISSUES r7 row 25): all
/// times are UTC shown with a trailing Z (Zulu time), because the
/// device clock offset is not set (ISSUES r5 known gap, `tz_offset_ms`
/// doc), and what the sent-message checkmarks mean (`status_marks`,
/// R6 row 20). Every line at or under the 38-column budget the other
/// three modals use (`overview_row`'s measured budget, main.rs:1303).
const HELP_TIME_AND_MARKS: &str = "Time and delivery marks:\n\nAll times show UTC with a trailing Z (\"17:20Z\" means 17:20 UTC, also called Zulu time). Showing your own local timezone instead: TODO.\n\nOne check: the server accepted your message. Two checks: their device has it, which is the last state you will see. \"not sent\" with a cross means it failed.";

/// F4: help, five chained notification modals sized for the screen.
/// The message-state legend is its own modal so the words the thread
/// and overview rows render (sending / sent / delivered / NOT SENT)
/// are defined somewhere the user can find, and so "delivered" is
/// named as the final state (ignore/notes-r4-marks.md section 5.4).
/// The fifth modal (ISSUES r7 row 25) covers UTC/Zulu time and the
/// checkmark glyphs the state legend predates; it did not fit in any
/// of the first four without overflowing the 38-column budget, so it
/// is a fifth modal rather than a rewrite of the others.
fn show_help(sigchat: &SigChat) {
    sigchat.notify(
        "sigchat: Signal for Precursor (alpha).\n\nFirst time: press F1, pick 'Link new\naccount', then on your phone: Signal >\nSettings > Linked devices > Link new\ndevice, and scan the QR.\n\nYour chats are the home list.\nup / down : pick a chat\nright or Enter : open it\nF2 : back to the list\n\nIn a chat: type, then Enter to send.",
    );
    sigchat.notify(
        "Message state (yours):\nsending : leaving this device\nsent : Signal's server has it\ndelivered : their device has it\nNOT SENT : failed, try again\n\ndelivered is the last state. Signal\nread receipts are optional and most\npeers here never send them, so\ndelivered means done.",
    );
    sigchat.notify(HELP_TIME_AND_MARKS);
    sigchat.notify(
        "Keys:\nF1 : account and settings\nF2 : chat list (home)\nF3 : new message, by username\nlike name.1234\nF4 : this help\n\nIn a message request: right\naccepts, down deletes, up shows\nwho is asking.\n\nThe center key raises the system\nmenu; the left arrow raises the\napp menu.\nWi-Fi lives in shellchat: wlan\nsetssid / setpass / join",
    );
    sigchat.notify_qr(
        "Full FAQ:\nscan to open on your phone",
        "https://github.com/tunnell/sigchat/blob/ui-xas/FAQ.md",
    );
}

/// Link entry point: the modal flow from lib.rs in front of the
/// worker's Cmd::LinkDevice. The LinkUrl, LinkComplete and LinkError
/// events land in handle_worker_event.
fn start_link(app: &mut AppStub, sigchat: &SigChat, cmd_tx: &Sender<Cmd>) {
    if app.linked {
        sigchat.notify("Already linked.");
        return;
    }
    let name = sigchat.device_name_modal();
    app.linking_in_progress = true;
    app.screen = Screen::Linking;
    // Busy animation plus staged status text for the whole ceremony;
    // the LinkComplete and LinkError arms turn the busy state off.
    sigchat.set_busy_state(true);
    sigchat.set_status_text(t!("sigchat.status.contacting", locales::LANG));
    if let Err(e) = cmd_tx.send_blocking(Cmd::LinkDevice { device_name: name }) {
        log::warn!("Cmd::LinkDevice send err: {:?}", e);
        app.linking_in_progress = false;
        app.screen = Screen::Menu;
        sigchat.set_busy_state(false);
        sigchat.notify("Worker unavailable; cannot link.");
    }
}

/// Confirm text for "Wipe and quit" (ISSUES r7 row 29).
const WIPE_CONFIRM_QUERY: &str = "Wipe and quit?\n\nThis permanently deletes your\nlinked account, keys, contacts,\nprofiles and message history\nfrom this device, then closes\nsigchat. This cannot be undone.";

/// "Wipe and quit" (ISSUES r7 row 29): confirm with a No-first
/// yes/no modal (`SigChat::confirm_no_first`; a dropped or
/// duplicated keypress on this rig is a documented failure mode, and
/// a gam radio modal cannot be cancelled, only committed, so the
/// destructive answer must never be the row a lost keystroke lands
/// on), then delete every PDDB dict this app owns, then close the
/// app. Modelled on `start_link`'s busy-staging pattern.
///
/// The delete itself is split across two steps because the dicts
/// live in two different places: `Cmd::Logout` reaches the worker's
/// `PddbStore`, the only thing that can delete `signal.state` and
/// the rest of `presage_store_pddb::Store::clear`'s set (contacts,
/// groups, profiles, protocol dicts), and `signal.state` goes first
/// inside that call. That is the hard safety requirement here: a
/// crash at any point after `Cmd::Logout` is sent can never again
/// present this device as linked, because `is_registered()`'s only
/// signal is gone before anything else is touched. The
/// `Event::LoggedOut` reply, once it arrives, is the trigger for
/// `finish_wipe_and_quit`: the `signal.threads.*` sweep,
/// `sigchat.dialogue`, `sigchat.account` (all reachable only via the
/// raw `pddb::Pddb` client, not the worker), then closing the app.
///
/// Full ordering rationale and dict inventory:
/// ignore/notes-r7-wipe-requirements.md sections 1 and 4.
fn wipe_and_quit(app: &mut AppStub, sigchat: &SigChat, cmd_tx: &Sender<Cmd>) {
    match sigchat.confirm_no_first(WIPE_CONFIRM_QUERY) {
        Some(true) => {
            app.screen = Screen::Wiping;
            app.wipe_quit_pending = true;
            sigchat.set_busy_state(true);
            sigchat.set_status_text("Wiping Signal data, please wait...");
            if let Err(e) = cmd_tx.send_blocking(Cmd::Logout) {
                log::warn!("sigchat/wipe: Cmd::Logout send err: {:?}", e);
                app.wipe_quit_pending = false;
                app.screen = Screen::Menu;
                sigchat.set_busy_state(false);
                sigchat.notify("Worker unavailable; wipe cancelled. Nothing was deleted.");
            }
        }
        Some(false) => sigchat.notify("Wipe cancelled. Nothing was deleted."),
        None => log::warn!("sigchat/wipe: confirm modal failed; wipe cancelled"),
    }
}

/// Prefix for the per-conversation message-body dicts
/// (`presage-store-pddb/src/content.rs` `THREAD_DICT_PREFIX`, cited
/// in ignore/notes-r7-wipe-requirements.md section 1a). There is no
/// fixed list of these dict names: one is created on demand per
/// contact or group ever messaged, so the only way to find them all
/// is to enumerate the live store.
const WIPE_THREAD_DICT_PREFIX: &str = "signal.threads.";

/// True when `dict` is a name this app owns and `finish_wipe_and_quit`
/// may delete. Both prefixes are exclusively sigchat's: a whole-tree
/// grep of xous-core for any other `"signal."`/`"sigchat."` dict
/// claimant found zero hits (ignore/notes-r7-wipe-requirements.md
/// section 1a). Defense in depth on every name a live `list_dict`
/// sweep returns: the maintainer's own instruction is "delete ONLY
/// dicts this app owns, never delete another app's data", so this
/// check runs even though the narrower prefix filter in
/// `wipe_sweep_targets` below would already exclude anything foreign.
fn is_sigchat_owned_dict(name: &str) -> bool {
    name.starts_with("signal.") || name.starts_with("sigchat.")
}

/// Given every dict name currently in the store (a live
/// `pddb::Pddb::list_dict(None)` snapshot), the subset
/// `finish_wipe_and_quit`'s sweep step must delete: every
/// `signal.threads.*` conversation dict, plus the two libs/chat- and
/// legacy-account-managed `sigchat.*` dicts nothing else in the wipe
/// path touches (`sigchat.dialogue`, ignore/notes-r7-wipe-requirements.md
/// section 1b; `sigchat.account`, dead pre-worker scaffolding kept
/// wiped defensively, same section).
///
/// Deliberately NOT included: `signal.state`, `signal.contacts`,
/// `signal.groups`, `signal.group_avatars`, `signal.profiles`,
/// `signal.profile_keys`, `signal.profile_avatars`,
/// `signal.sticker_packs`, and the 14 `signal.protocol.{aci,pni}.*`
/// dicts (deleted by `Cmd::Logout` -> `presage_store_pddb::Store::
/// clear`, already correct and already tested at that layer), and
/// `signal.request_state` (deleted by `RequestStore::wipe`, called
/// from `reset_to_unlinked`). Listing any of those again here would
/// only be able to drift out of sync with the code that actually
/// owns them. Pure and order-independent: the only hard ordering
/// rule in this wipe, `signal.state` before everything else, is
/// satisfied upstream by `Store::clear` itself, not by this function.
fn wipe_sweep_targets(all_dicts: &[String]) -> Vec<String> {
    all_dicts
        .iter()
        .filter(|d| is_sigchat_owned_dict(d))
        .filter(|d| {
            d.starts_with(WIPE_THREAD_DICT_PREFIX)
                || d.as_str() == sigchat::SIGCHAT_DIALOGUE
                || d.as_str() == sigchat::SIGCHAT_ACCOUNT
        })
        .cloned()
        .collect()
}

/// The `Event::LoggedOut` continuation of `wipe_and_quit` (ISSUES r7
/// row 29), reached only when `app.wipe_quit_pending` was set: the
/// worker has finished `Store::clear` (`signal.state` and the rest of
/// its set are gone), and `reset_to_unlinked` has already run
/// (`signal.request_state` is gone via `RequestStore::wipe`). What is
/// left is the raw-`pddb::Pddb`-only sweep (`wipe_sweep_targets`) plus
/// closing the app.
///
/// On any delete failure: stop, do not quit, tell the user plainly
/// and leave the account menu usable so they can retry (ISSUES r7
/// row 29 / ignore/notes-r7-wipe-requirements.md section 4 step 5,
/// "a half-wiped store masquerading as a clean unlinked landing
/// screen is worse than an app that honestly says this didn't
/// finish"). On success: notify, then `SigChat::quit`.
fn finish_wipe_and_quit(app: &mut AppStub, sigchat: &SigChat) {
    let pddb = pddb::Pddb::new();
    pddb.try_mount();
    let all_dicts = match pddb.list_dict(None) {
        Ok(dicts) => dicts,
        Err(e) => {
            log::warn!("sigchat/wipe: list_dict failed: {:?}", e);
            sigchat.set_busy_state(false);
            app.screen = Screen::Menu;
            sigchat.notify(
                "Wipe did not fully complete: could not\nlist remaining Signal data. Some data\nmay still be on this device. Try\nWipe and quit again.",
            );
            app.render(sigchat);
            return;
        }
    };
    let targets = wipe_sweep_targets(&all_dicts);
    let mut failed: Vec<String> = Vec::new();
    for dict in &targets {
        if let Err(e) = pddb.delete_dict(dict, None) {
            log::warn!("sigchat/wipe: delete_dict({}) failed: {:?}", dict, e);
            failed.push(dict.clone());
        }
    }
    log::info!(
        "sigchat/wipe: sweep targets={} failed={}",
        targets.len(),
        failed.len()
    );
    sigchat.set_busy_state(false);
    if !failed.is_empty() {
        app.screen = Screen::Menu;
        sigchat.notify(&format!(
            "Wipe did not fully complete:\n{} item(s) failed to delete.\nSome Signal data may remain on\nthis device. Open Wipe and quit\nagain to retry.",
            failed.len()
        ));
        app.render(sigchat);
        return;
    }
    sigchat.notify("Signal data wiped. Closing sigchat now.");
    sigchat.quit();
    // Only reached if the process failed to actually quit (hosted
    // build, or the send itself errored, both logged inside
    // SigChat::quit): fall back to a clean pre-link screen rather
    // than leaving the app stuck on Screen::Wiping forever.
    app.screen = Screen::Menu;
    app.render(sigchat);
}

/// The icontray IME never enters menu mode for this app's compose
/// canvas, so F1-F4 (0x11-0x14) run the ordinary prediction-insert
/// path and splice that slot's icontray glyph into the line instead
/// of surfacing as a control code; strip ASCII control bytes and the
/// four icontray glyphs (plus surrounding whitespace) from a
/// composed line before it is used anywhere, or an icon glyph rides
/// the wire to the remote peer.
fn sanitize_compose_line(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_ascii_control() && !matches!(c, '\u{2699}' | '\u{1F4AC}' | '\u{1F4DD}' | '\u{2753}'))
        .collect::<String>()
        .trim()
        .to_string()
}

/// Byte cap for a sanitized inbound body: POST_TEXT_MAX minus a
/// margin for the ellipsis and rkyv overhead.
const INBOUND_BODY_MAX: usize = chat::POST_TEXT_MAX - 128;

/// Sanitize an inbound message body before it reaches the store
/// (ISSUES r5 row 15, hardening; ignore/notes-r5-author-identity.md
/// section 4). This is defense in depth, not the anti-spoof
/// mechanism itself (that is the header's position outside the bubble
/// border plus its Bold weight): it drops ASCII control characters
/// except `\n` (so `\r`, `\t` and the F1-F4 codes U+0011..U+0014
/// cannot ride in), drops the four icontray glyphs to match the
/// outbound filter, collapses runs of three or more newlines to two
/// so one message cannot push the thread off screen, and truncates at
/// the post text limit. Legitimate multi-line bodies keep their
/// newlines: a body line reading "Bob (09:00)" is harmless because it
/// renders Regular inside the border while the real header sits Bold
/// outside it.
fn sanitize_inbound_body(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(INBOUND_BODY_MAX));
    let mut newline_run = 0usize;
    let mut truncated = false;
    for c in s.chars() {
        if c.is_ascii_control() && c != '\n' {
            continue;
        }
        if matches!(c, '\u{2699}' | '\u{1F4AC}' | '\u{1F4DD}' | '\u{2753}') {
            continue;
        }
        if c == '\n' {
            newline_run += 1;
            if newline_run > 2 {
                continue;
            }
        } else {
            newline_run = 0;
        }
        if out.len() + c.len_utf8() > INBOUND_BODY_MAX {
            truncated = true;
            break;
        }
        out.push(c);
    }
    if truncated {
        out.push('\u{2026}');
    }
    out
}

// ---- hold until named (ISSUES r5 row 14) ----
//
// An inbound message from a sender whose label is still a raw uuid is
// held, bounded, while the profile fetch the worker already queued is
// in flight (piggyback, not start: there is no Cmd::FetchProfile).
// Everything observable (store insert, repaint, unread count, vibe)
// happens at deliver time, so a held message has no effect until it
// is delivered, and every trigger funnels through one idempotent
// flush that walks the FIFO from the front so per-thread order can
// never invert. Messages are never lost: the deadline releases with
// the best label available.

/// Bounded wait for a name before an inbound message posts. Must
/// clear the worker's 1 s receive-idle gate plus one profile round
/// trip, and stay under the seconds at which a person decides the app
/// is broken.
///
/// Measured, no longer a guess: on the 2026-08-16 live run the first
/// cold-boot fetch for Alice started before the deadline and finished
/// after it, so the hold released at `held_ms=3001` still carrying
/// the raw uuid, and `worker/profile: fetch done ... name=..lice`
/// landed later in the same log (ignore/tmp-r5/r5-run.log lines 519,
/// 525, 572). That is one observation, not a p95, so this takes the
/// spec's sanctioned ceiling rather than anything larger. The label
/// is no longer *dependent* on winning that race either: a late
/// ContactResolved now renames buffered request messages too (see
/// `msgreq::RequestStore::resolve_author_labels`), so this value only
/// decides whether the name is right on the first paint or a moment
/// later. Never raise it past 5000.
const HOLD_MS: u64 = 5000;
/// Normal admission ceiling for new holds. Messages for a thread that
/// already has something held bypass it (order comes first).
const HOLD_CAPACITY: usize = 8;
/// Full-flush threshold: at this depth the whole queue flushes in
/// order and the new message delivers normally. Memory bounded, order
/// preserved.
const HOLD_HARD_CAP: usize = 32;

/// The parsed fields of an Event::Message, held or delivered as one
/// unit. `deliver_message` consumes exactly these, so the delivery
/// path is the same whether a message was held or not.
struct InboundMessage {
    /// The authenticated sender ACI (envelope-derived).
    aci: Uuid,
    /// The thread this message files under: the sender ACI for 1:1,
    /// the GV2-derived pseudo-uuid for groups.
    thread: Uuid,
    group: bool,
    author_label: String,
    sender_name: Option<String>,
    sender_phone: Option<String>,
    group_title: Option<String>,
    body: String,
    timestamp: u64,
    outgoing: bool,
}

/// One held inbound message plus its release bookkeeping. All times
/// are unix ms from `unix_now_ms()` so hold arithmetic never mixes
/// clock bases.
struct Held {
    m: InboundMessage,
    aci: Uuid,
    thread: Uuid,
    arrived_ms: u64,
    deadline_ms: u64,
}

/// Why a flush walk is running; decides which held heads release.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FlushCause {
    /// The xas-hold-timer fired: release heads whose deadline passed.
    Deadline,
    /// Event::ContactResolved for this ACI: its messages need no
    /// further wait.
    Resolved(Uuid),
    /// A composed line was sent into the held thread: release
    /// everything so a message the user just sent can never be
    /// ordered ahead of an older held one (ISSUES r5 row 14's
    /// ordering invariant). This used to also fire on a plain
    /// navigation keypress (any of F1-F4, the arrows); that trigger
    /// is gone (ISSUES r6 row 19) because it let the very keypress
    /// that leaves the boot screen release a hold before the name
    /// arrived, painting the raw uuid the hold exists to hide
    /// (ignore/demo/hosted-run.log, "cause=navigation held_ms=145").
    Compose,
    /// The hard cap tripped: release everything, in order.
    Capacity,
    /// A terminal worker event (receive error, logout, auth expired,
    /// conflicting device, shutdown): release everything.
    Terminal,
}

/// Should this inbound message wait for its sender's name? Pure, so
/// the whole decision table is unit-testable with no rig. Rule 1
/// (thread already held) comes first on purpose: once anything for a
/// thread is held, everything later for that thread is held too, or
/// the store's insertion order would disagree with the timestamps.
fn hold_decision(
    outgoing: bool,
    author_label: &str,
    has_username_hint: bool,
    already_attempted: bool,
    thread_already_held: bool,
    held_len: usize,
) -> bool {
    if thread_already_held {
        return true; // order first
    }
    if outgoing {
        return false;
    }
    if held_len >= HOLD_CAPACITY {
        return false;
    }
    if !crate::dialogue::looks_like_raw_uuid(author_label) {
        return false;
    }
    if has_username_hint {
        return false;
    }
    if already_attempted {
        return false;
    }
    true
}

/// How many held heads release for `cause` at `now_ms`: the walk goes
/// strictly from the front and stops at the first head that must keep
/// waiting, so delivery order equals arrival order. Head-of-line
/// blocking is bounded because deadlines are monotone in arrival
/// order. Pure, so the flush semantics are unit-testable with no rig.
fn releasable_prefix(held: &VecDeque<Held>, cause: FlushCause, now_ms: u64) -> usize {
    let mut n = 0;
    for h in held.iter() {
        let release = match cause {
            FlushCause::Compose | FlushCause::Capacity | FlushCause::Terminal => true,
            FlushCause::Deadline => now_ms >= h.deadline_ms,
            FlushCause::Resolved(aci) => aci == h.aci || now_ms >= h.deadline_ms,
        };
        if release {
            n += 1;
        } else {
            break;
        }
    }
    n
}

/// The per-head cause word for the release log line.
fn release_cause_label(cause: FlushCause, h: &Held, now_ms: u64) -> &'static str {
    match cause {
        FlushCause::Compose => "compose",
        FlushCause::Capacity => "capacity",
        FlushCause::Terminal => "terminal",
        FlushCause::Deadline => "deadline",
        FlushCause::Resolved(aci) if aci == h.aci => "resolved",
        FlushCause::Resolved(_) => {
            debug_assert!(now_ms >= h.deadline_ms);
            "deadline"
        }
    }
}

/// The `FlushCause` a raw Chat UI key event should trigger, if any.
/// Always `None` (ISSUES r6 row 19): a plain navigation keypress (any
/// of F1-F4, the arrows) used to flush the whole held queue
/// unconditionally, on the theory that a three-second-stale screen is
/// worse than an unresolved label, but that let the very keypress
/// that leaves the boot screen release a hold before the sender's
/// name arrived, painting the raw uuid the hold exists to hide
/// (ignore/demo/hosted-run.log, "sigchat/hold: released aci=..46a4
/// ts=... cause=navigation held_ms=145"). A composed line still
/// releases (`handle_compose`, `FlushCause::Compose`), but that
/// arrives on a different opcode, not as a `ChatEvent`, so it never
/// passes through this function. Pure, and this is what
/// `SigchatOp::Event` calls, so a regression that reintroduces a
/// keypress-triggered flush shows up here.
fn flush_cause_for_event(_event: Option<ChatEvent>) -> Option<FlushCause> { None }

/// Deliver every releasable held message, in arrival order, then
/// repaint once. Idempotent: a spurious wake finds nothing releasable
/// and returns without touching the screen.
fn flush_holds(app: &mut AppStub, sigchat: &SigChat, cause: FlushCause) {
    let now_ms = unix_now_ms();
    let n = releasable_prefix(&app.held, cause, now_ms);
    if n == 0 {
        return;
    }
    for _ in 0..n {
        let h = app.held.pop_front().expect("releasable prefix within queue");
        log::info!(
            "sigchat/hold: released aci={} ts={} cause={} held_ms={} label=\"{}\"",
            presage_store_pddb::log_id(&h.aci.to_string()),
            h.m.timestamp,
            release_cause_label(cause, &h, now_ms),
            now_ms.saturating_sub(h.arrived_ms),
            h.m.author_label,
        );
        deliver_message(app, sigchat, h.m);
    }
    app.render(sigchat);
}

/// Whether a message just delivered into `uuid`'s conversation should
/// be marked read right now (ISSUES r9 row 40): only when that thread
/// is the one actually open on screen, and never for a pending
/// message-request view, whose buffered messages are deliberately
/// kept out of `MessageStore` and must stay that way. `screen` and
/// `is_pending` are passed in rather than an `&AppStub` so this stays
/// a pure function, testable without constructing one.
fn should_mark_read_on_deliver(screen: &Screen, uuid: Uuid, is_pending: bool) -> bool {
    matches!(screen, Screen::Thread { uuid: current } if *current == uuid) && !is_pending
}

/// Deliver one inbound (or sync-sent) message: the message-request
/// gate (ISSUES r5 row 16), then store insert, thread title, live
/// append or overview rebuild, and the vibe. This is the lifted
/// body of the Event::Message arm; the arm itself only decides hold
/// or deliver (ISSUES r5 row 14), so held messages pass through the
/// gate too.
///
/// THE MESSAGE-REQUEST GATE (plan section 4.2). Three cases for an
/// inbound message: Accepted delivers exactly as before the gate
/// existed; Pending buffers in the request buffer, out of
/// `MessageStore`, with no vibe; no-state-yet either grandfathers
/// or gates (see below). A sync-sent transcript (outgoing) is an
/// implicit accept: the user is messaging this thread from the
/// phone.
///
/// Grandfathering (first boot with the feature): the
/// signal.request_state dict starts empty, so every pre-existing
/// thread is grandfathered lazily at its next inbound message: any
/// thread that already has an outgoing message is Accepted
/// implicitly, and pure-inbound threads become Pending, surfacing
/// once as a request. "Has an outgoing message" is what the app can
/// see, i.e. this session's RAM history including sync-sent
/// transcripts, since PDDB history hydration does not exist yet
/// (issue #2, store.rs module doc); once hydration lands the same
/// rule extends across reboots unchanged.
///
/// No attention signals pre-accept (plan section 7, decision 5,
/// narrowed invariant): nothing app-side needs suppressing because
/// this stack sends no receipts of any kind and no typing
/// indicators. Re-verified for this change [src]: the worker only
/// consumes inbound DELIVERY receipts (xous-signal-worker
/// lib.rs:1525-1570), its only ReceiptMessage construction is a
/// test fixture inside `#[cfg(test)]` (lib.rs:2648-2656), and the
/// manager wrapper's receipt/typing configuration entry point is
/// still `todo!()` (crates/sigchat/manager.rs:114-121). Full trace:
/// ignore/notes-msgreq-protocol.md Q3 and Q4.
fn deliver_message(app: &mut AppStub, sigchat: &SigChat, m: InboundMessage) {
    let InboundMessage {
        aci: _,
        thread: uuid,
        group,
        author_label,
        sender_name,
        sender_phone,
        group_title,
        body,
        timestamp,
        outgoing,
    } = m;
    if outgoing {
        // Implicit accept (plan 4.1 exemption, decision 6's spirit
        // cross-device): an outgoing transcript proves the user is
        // talking to this thread. Pending drains its buffer first so
        // the conversation keeps arrival order.
        match app.reqs.state(uuid) {
            Some(msgreq::RequestState::Pending) => msgreq_accept_into_store(app, uuid, "sync-sent"),
            Some(msgreq::RequestState::Accepted) => {}
            _ => {
                app.reqs.note_exempt(uuid, "sync-sent");
            }
        }
        app.store.push_synced_outgoing(uuid, body, timestamp, group);
        // The row's author is "You"; the peer's resolved name
        // labels the thread, so a conversation seeded only by
        // phone-side sends still reads as the peer's.
        if !group && (sender_name.is_some() || sender_phone.is_some()) {
            app.store.set_thread_title(uuid, &author_label);
        }
    } else {
        // Remember the peer's number whenever an envelope carries one,
        // so the thread's status line can name who you are talking to
        // (ISSUES r11 row 45). Recorded for gated requests too: it is
        // identity, not content, and the request view already shows it
        // in the UP info modal.
        if !group {
            if let Some(phone) = sender_phone.as_deref() {
                app.store.set_peer_phone(uuid, phone);
            }
        }
        let state = app.reqs.state(uuid);
        match msgreq::gate_decision(state, app.store.is_self_initiated(uuid)) {
            GateOutcome::Deliver => {
                app.store.push_incoming(uuid, author_label, body, timestamp, group);
            }
            GateOutcome::DeliverNewlyAccepted => {
                app.reqs.note_exempt(uuid, "outgoing-history");
                app.store.push_incoming(uuid, author_label, body, timestamp, group);
            }
            GateOutcome::GatePending => {
                // First contact, a still-undecided request, or a
                // rejected sender trying again: buffer outside the
                // store, mark the overview row as a request, and
                // return before the vibe. Nothing observable leaves
                // the device (see the fn doc's invariant note).
                app.reqs.buffer_pending(
                    uuid,
                    PendingMsg { author_label, body, timestamp, group },
                    sender_phone,
                );
                log::info!(
                    "sigchat/msgreq: uuid={} state=pending cause=inbound buffered={}",
                    presage_store_pddb::log_id(&uuid.to_string()),
                    app.reqs.pending(uuid).map(|p| p.msgs.len()).unwrap_or(0),
                );
                // A resolved group name still labels the request row.
                if let Some(title) = group_title.as_deref() {
                    app.store.set_thread_title(uuid, title);
                }
                if matches!(app.screen, Screen::Thread { uuid: current } if current == uuid) {
                    // Looking at the request: re-render its view
                    // with the new row (replaces posts in place).
                    open_pending_thread(app, sigchat, uuid);
                } else if matches!(app.screen, Screen::Home) {
                    show_overview(app, sigchat);
                }
                return;
            }
        }
    }
    // A resolved group name labels the thread; None keeps the
    // uuid-prefix fallback until a later message resolves it.
    if let Some(title) = group_title.as_deref() {
        app.store.set_thread_title(uuid, title);
    }
    // Live-append when the message's thread is on screen; the
    // batch-end render repaints, the PostAdd carries the row.
    if matches!(app.screen, Screen::Thread { uuid: current } if current == uuid) {
        let offset_ms = app.tz_offset_ms;
        if let Some(msg) = app.store.thread_messages(uuid).find(|msg| msg.timestamp == timestamp) {
            let (author, ts, header, text, footer) = row_for(msg, &app.store, offset_ms);
            // The date separator (ISSUES r6 row 21) needs the
            // timestamp of the thread's message immediately before
            // this one, if any, so a live-appended row gets one
            // exactly when a full re-render would have given it one.
            let prev_ts =
                app.store.thread_messages(uuid).map(|m| m.timestamp).filter(|&t| t < ts).max();
            post_row_with_date_separator(
                sigchat,
                uuid,
                prev_ts,
                ts,
                offset_ms,
                &author,
                header.as_deref(),
                &text,
                footer.as_deref(),
            );
        }
    }
    // The thread this message just landed in may be the one on
    // screen right now: mark it read immediately. Without this a
    // second message arriving while its thread is already open is
    // appended live but never read, and stays counted in
    // total_unread() forever (ISSUES r9 row 40: Alice's second
    // message did exactly this; the overview render line proved it,
    // the "(1)" badge sat on her row, not on Bob's pending request,
    // which contributes nothing to total_unread() since it is
    // buffered outside MessageStore, not on it never being marked
    // read). `should_mark_read_on_deliver` is the pure predicate so
    // this wiring is unit-testable without a live SigChat/GAM
    // connection; `GateOutcome::GatePending` above already returned
    // before reaching this point, so a pending request's messages
    // (deliberately kept out of MessageStore) can never take this
    // branch in practice, and the predicate's `is_pending` check is
    // belt and braces on top of that.
    if should_mark_read_on_deliver(&app.screen, uuid, app.reqs.is_pending(uuid)) {
        app.store.mark_thread_read(uuid);
    }
    // On the overview, a new message re-ranks the list and
    // bumps the unread counts; rebuild it in place.
    if matches!(app.screen, Screen::Home) {
        show_overview(app, sigchat);
    }
    // Physical cue for messages from others; our own sends
    // echoing back from the phone stay silent. A missed vibe
    // must not affect delivery.
    if !outgoing {
        app.llio.vibe(llio::VibePattern::Double).ok();
    }
}

/// A composed line arrived for the current thread. The group
/// reply-block lives here: libs/chat accepts a composed line for
/// any dialogue, so the guard must sit where the line arrives or the
/// 27d801d mis-deliver returns (xas send_compose, gam_app.rs:906-928).
fn handle_compose(app: &mut AppStub, sigchat: &SigChat, cmd_tx: &Sender<Cmd>, body: String) {
    let body = sanitize_compose_line(&body);
    let uuid = match app.screen {
        Screen::Thread { uuid } => uuid,
        // Enter on the overview: the composed line (usually empty)
        // opens the conversation under the cursor.
        Screen::Home => {
            open_selected(app, sigchat);
            return;
        }
        // Enter on the landing page leaves for the overview, ready
        // or not.
        Screen::Boot => {
            show_overview(app, sigchat);
            return;
        }
        _ => {
            log::info!("composed line with no thread open; dropped ({} bytes)", body.len());
            return;
        }
    };
    if body.trim().is_empty() {
        return;
    }
    if app.reqs.is_pending(uuid) {
        // Compose into a Pending thread is an implicit accept (plan
        // section 7, decision 6: send accepts, then sends), with one
        // carve-out: a group request cannot be replied to at all
        // (group send is unsupported), so refuse WITHOUT accepting;
        // a send that never happens must not resolve the request.
        if app.reqs.pending(uuid).is_some_and(|p| p.is_group()) {
            log::info!("compose into pending group request refused");
            app.set_transient_hint("Group reply not supported yet");
            app.render(sigchat);
            return;
        }
        msgreq_accept_into_store(app, uuid, "compose");
        // Re-render as a normal thread: the drained rows post and
        // the instruction bar disappears; the compose below then
        // appends the outgoing row on top.
        open_thread(app, sigchat, uuid);
    }
    if app.store.is_group_thread(uuid) {
        log::info!("compose into group thread refused");
        // A refusal notice, not an ongoing condition: the "operation"
        // (the compose attempt) is already over by the time this
        // runs, so it self-clears after one render tick or the next
        // screen change instead of sticking around (ISSUES r4 row 13).
        app.set_transient_hint("Group reply not supported yet");
        app.render(sigchat);
        return;
    }
    // A real send into a thread releases every held message first
    // (ISSUES r5 row 14, kept in r6 row 19): the alternative is an
    // outgoing row ordered ahead of an older held one, which the FIFO
    // hold exists to prevent. This sits HERE, past every guard above,
    // and not at the top of the function, because "a composed line
    // arrived" is not the same event as "the user sent something":
    // Enter on the boot screen and Enter on the overview both arrive
    // as an empty compose, and flushing on those defeated the whole
    // hold. Observed in the first r6 recording, where the Enter that
    // leaves the boot screen released Alice's message 256 ms after it
    // arrived and the row painted as a raw uuid again
    // (`sigchat/hold: released ... cause=compose held_ms=256`).
    flush_holds(app, sigchat, FlushCause::Compose);
    let timestamp = unix_now_ms();
    app.store.push_outgoing_pending(uuid, body.clone(), timestamp);
    log_mark(timestamp, Some(uuid), "sending", "compose");
    // optimistic local echo, footer showing the bare time (sending
    // has no mark glyph; ISSUES r6 row 20b)
    let offset_ms = app.tz_offset_ms;
    if let Some(m) = app.store.thread_messages(uuid).find(|m| m.timestamp == timestamp) {
        let (author, ts, header, text, footer) = row_for(m, &app.store, offset_ms);
        let prev_ts = app.store.thread_messages(uuid).map(|m| m.timestamp).filter(|&t| t < ts).max();
        post_row_with_date_separator(
            sigchat,
            uuid,
            prev_ts,
            ts,
            offset_ms,
            &author,
            header.as_deref(),
            &text,
            footer.as_deref(),
        );
        sigchat.redraw();
    }
    let send = Cmd::SendMessage { recipient: uuid.to_string(), body, timestamp };
    if cmd_tx.send_blocking(send).is_err() {
        app.store.mark_send_failed(timestamp);
        log_mark(timestamp, Some(uuid), "not-sent", "SendError");
        repost_row(app, sigchat, timestamp);
    }
}

/// From xas gam_app.rs:837-889: opt-in mock history for
/// hosted UI work, keyed on XAS_MOCK_MESSAGES=1. Harmless on rv32
/// (no env there).
fn seed_mock_messages_if_requested(app: &mut AppStub) {
    if std::env::var("XAS_MOCK_MESSAGES").ok().as_deref() != Some("1") {
        return;
    }
    log::info!("sigchat: XAS_MOCK_MESSAGES=1, seeding mock history");

    let now_ms = unix_now_ms();
    let alice = Uuid::from_u128(0x0a11ce_aaaaaa_bbbbbb_cccccc_dddddd_001);
    let bob = Uuid::from_u128(0x0b0b_bbbbbb_cccccc_dddddd_eeeeee_002);
    let dad = Uuid::from_u128(0xdad0_cccccc_dddddd_eeeeee_ffffff_003);
    let unknown = Uuid::from_u128(0x9999_dddddd_eeeeee_ffffff_111111_004);
    // Pseudo-thread uuid a GV2 group would file under (derived from
    // a mock master key the same way handle_worker_event does it).
    let party = Uuid::new_v5(&Uuid::NAMESPACE_OID, &[0x42u8; 32]);

    let mocks: &[(Uuid, &str, &str, u64, bool, SendStatus, bool)] = &[
        (alice, "Alice", "sure, meet at 6", 2 * 60_000, false, SendStatus::Sent, false),
        (alice, "Alice", "I'll bring drinks", 1 * 60_000, false, SendStatus::Sent, false),
        (alice, "Alice", "actually make it 6:30", 30_000, false, SendStatus::Sent, false),
        (bob, "Bob", "did you get the file?", 12 * 60_000, false, SendStatus::Sent, false),
        (bob, "You", "yes, on my way", 11 * 60_000, true, SendStatus::Delivered, false),
        (bob, "Bob", "thanks!", 5 * 60_000, false, SendStatus::Sent, false),
        (dad, "Dad", "lunch sunday?", 25 * 60 * 60_000, false, SendStatus::Sent, false),
        (dad, "You", "On my way", 24 * 60 * 60_000, true, SendStatus::Delivered, false),
        (unknown, "+14155550199", "Your Uber has arrived", 3 * 60 * 60_000, false, SendStatus::Sent, false),
        (unknown, "+14155550199", "Your driver is waiting", 2 * 60 * 60_000, false, SendStatus::Sent, false),
        (party, "Bob", "the party is off", 8 * 60_000, false, SendStatus::Sent, true),
        (party, "Carol", "aw, next week then?", 7 * 60_000, false, SendStatus::Sent, true),
    ];

    app.store.seed(mocks.iter().map(|(uuid, label, body, age_ms, outgoing, status, group)| {
        ThreadMessage {
            uuid: *uuid,
            author_label: label.to_string(),
            body: body.to_string(),
            timestamp: now_ms.saturating_sub(*age_ms),
            outgoing: *outgoing,
            status: *status,
            read: *outgoing, // outgoing always read; incoming starts unread
            group: *group,
        }
    }));
    // Mark linked so the demo behaves like a populated device rather
    // than the pre-link welcome.
    app.linked = true;
    app.screen = Screen::Home;
    app.home_focus = 0;
}

/// Unix milliseconds, or 0 if the system clock is before the epoch.
/// (xas gam_app.rs:891-896.)
fn unix_now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}


fn main() -> ! {
    let stack_size = 1024 * 1024;
    std::thread::Builder::new()
        .stack_size(stack_size)
        .spawn(wrapped_main)
        .unwrap()
        .join()
        .unwrap()
}

fn wrapped_main() -> ! {
    log_server::init_wait().unwrap();
    log::set_max_level(log::LevelFilter::Info);
    log::info!("my PID is {}", xous::process::id());

    // A floor, not a target: a big-heap kernel already starts every
    // process at 12 MiB and lowering that runs the Signal stack out of
    // memory before the first screen is drawn.
    const HEAP_LARGER_LIMIT: usize = 2048 * 1024;
    let result = xous::rsyscall(xous::SysCall::AdjustProcessLimit(
        xous::Limits::HeapMaximum as usize,
        0,
        HEAP_LARGER_LIMIT,
    ));

    if let Ok(xous::Result::Scalar2(1, current_limit)) = result {
        if current_limit < HEAP_LARGER_LIMIT {
            xous::rsyscall(xous::SysCall::AdjustProcessLimit(
                xous::Limits::HeapMaximum as usize,
                current_limit,
                HEAP_LARGER_LIMIT,
            ))
            .unwrap();
            log::info!("Heap limit increased to: {}", HEAP_LARGER_LIMIT);
        } else {
            log::info!("Heap limit kept at: {}", current_limit);
        }
    } else {
        panic!("Unsupported syscall!");
    }

    let xns = xous_names::XousNames::new().unwrap();
    let sid = xns
        .register_name(SERVER_NAME_SIGCHAT, None)
        .expect("can't register server");
    log::trace!("registered with NS -- {:?}", sid);

    let chat = Chat::new(
        gam::APP_NAME_SIGCHAT,
        gam::APP_MENU_0_SIGCHAT,
        Some(xous::connect(sid).unwrap()),
        Some(SigchatOp::Post as usize),
        Some(SigchatOp::Event as usize),
        Some(SigchatOp::Rawkeys as usize),
    );

    let cid = xous::connect(sid).unwrap();
    for (name, op) in [
        ("Conversations...", MenuOp::Threads),
        ("Link device", MenuOp::Link),
        ("Help", MenuOp::Help),
    ] {
        chat.menu_add(gam::MenuItem {
            name: String::from(name),
            action_conn: Some(cid),
            action_opcode: SigchatOp::Menu as u32,
            action_payload: MenuPayload::Scalar([op as u32, 0, 0, 0]),
            close_on_select: true,
        })
        .expect("failed add menu");
    }
    // tray icons for the four function keys: account, chats, new message, help.
    // The emoji glyph sheet ships in both the hosted and precursor blitstr2 builds.
    chat.set_icontray_labels(["\u{2699}", "\u{1F4AC}", "\u{1F4DD}", "\u{2753}"])
        .unwrap_or_else(|e| log::warn!("set_icontray_labels failed: {e:?}"));
    // Opt in to the IMEF's menu mode (the call vault ships,
    // vault/prereqs.rs): F1-F4 then surface as control strings on the
    // input line, which libs/chat drops, instead of splicing the
    // icontray glyph into the compose line. The F1-F4 app actions are
    // unaffected: they arrive via the rawkeys fanout as ChatEvent::F1-F4.
    // sanitize_compose_line stays as defense in depth on the wire.
    chat.set_imef_menu_mode(true)
        .unwrap_or_else(|e| log::warn!("set_imef_menu_mode failed: {e:?}"));
    chat.menu_add(gam::MenuItem {
        name: String::from(t!("sigchat.menu.close", locales::LANG)),
        action_conn: Some(cid),
        action_opcode: SigchatOp::Menu as u32,
        action_payload: MenuPayload::Scalar([MenuOp::Noop as u32, 0, 0, 0]),
        close_on_select: true,
    })
    .expect("failed add menu");

    let (store, store_mounted, kv_backend) = build_store();
    let (cmd_tx, cmd_rx) = bounded::<Cmd>(CHAN_CAP);
    let (event_tx, event_rx) = bounded::<Event>(CHAN_CAP);
    let worker = run_signal_worker(store, cmd_rx, event_tx);
    log::info!("xas: worker started");

    // === Worker-event forwarder ===
    //
    // gam_app's main loop blocks on `xous::receive_message(sid)`,
    // but worker events arrive on `event_rx`. A dedicated thread
    // bridges the two: it blocks on `event_rx.recv_blocking`,
    // pushes each event onto a shared deque, and pokes our SID via
    // a `SigchatOp::WorkerEvent` scalar so our main loop wakes and
    // drains the deque.
    let pending_events: Arc<Mutex<VecDeque<Event>>> = Arc::new(Mutex::new(VecDeque::new()));
    let self_cid: CID = xous::connect(sid).expect("self-connect failed");
    {
        let pending = pending_events.clone();
        let event_rx = event_rx.clone();
        std::thread::Builder::new()
            .name("xas-event-forwarder".into())
            .spawn(move || {
                while let Ok(event) = event_rx.recv_blocking() {
                    pending.lock().unwrap().push_back(event);
                    let _ = xous::send_message(
                        self_cid,
                        Message::new_scalar(SigchatOp::WorkerEvent.to_usize().unwrap(), 0, 0, 0, 0),
                    );
                }
                log::warn!("xas/gam_app: event forwarder exited (event_rx closed)");
            })
            .expect("spawn forwarder failed");
    }

    // === Hold-until-named deadline timer (ISSUES r5 row 14) ===
    //
    // One long-lived thread, modelled on the event forwarder above:
    // it sleeps until each queued deadline and pokes the main loop
    // with SigchatOp::HoldExpired. Deadlines arrive monotone (one per
    // hold, HOLD_MS after arrival) so the FIFO channel keeps them
    // ordered, and flush_holds is idempotent so a spurious wake costs
    // nothing.
    let (hold_tx, hold_rx) = async_channel::unbounded::<u64>();
    {
        let timer_cid = self_cid;
        std::thread::Builder::new()
            .name("xas-hold-timer".into())
            .spawn(move || {
                let tt = ticktimer_server::Ticktimer::new().unwrap();
                while let Ok(deadline_ms) = hold_rx.recv_blocking() {
                    let now = unix_now_ms();
                    if deadline_ms > now {
                        tt.sleep_ms((deadline_ms - now) as usize).ok();
                    }
                    let _ = xous::send_message(
                        timer_cid,
                        Message::new_scalar(SigchatOp::HoldExpired.to_usize().unwrap(), 0, 0, 0, 0),
                    );
                }
                log::warn!("xas-hold-timer exited (hold_tx closed)");
            })
            .expect("spawn hold timer failed");
    }

    let mut app = AppStub::new(hold_tx, kv_backend);
    // First offset read plus its sigchat/time log line (ISSUES r5 row
    // 15: the header renders local time, or UTC with a Z when the
    // wall clock was never set).
    app.refresh_tz_offset(true);
    seed_mock_messages_if_requested(&mut app);

    // Modals handles for the worker-event handler; SigChat owns its
    // own connection internally.
    let modals_xns = xous_names::XousNames::new().unwrap();

    let sigchat = SigChat::new(&chat);
    show_boot(&mut app, &sigchat, store_mounted);
    let mut user_post: Option<String> = None;
    loop {
        let msg = xous::receive_message(sid).unwrap();
        log::debug!("got message {:?}", msg);
        match FromPrimitive::from_usize(msg.body.id()) {
            Some(SigchatOp::Event) => {
                log::info!("got Chat UI Event");
                xous::msg_scalar_unpack!(msg, event_code, _, _, _, {
                    // ISSUES r6 row 19: a raw Chat UI key event no
                    // longer releases held rows on its own (see
                    // flush_cause_for_event's doc for why). The
                    // remaining triggers (deadline, ContactResolved,
                    // capacity, hard-cap, terminal worker events, and
                    // a compose/send into the held thread, see
                    // handle_compose) still cover every case that
                    // actually needs a hold released.
                    if let Some(cause) = flush_cause_for_event(FromPrimitive::from_usize(event_code)) {
                        flush_holds(&mut app, &sigchat, cause);
                    }
                    match FromPrimitive::from_usize(event_code) {
                        Some(ChatEvent::Focus) => {
                            // The repeating non-blocking account probe
                            // (xas gam_app.rs:1277-1283): foreground is
                            // the first moment the PDDB is reliably
                            // unlocked, and the guard stops re-asking
                            // once an answer or a link has arrived.
                            // Nothing but LinkCancel survives an
                            // in-flight link (xous-signal-worker
                            // lib.rs:358), so no probe during one.
                            if !app.linked && !app.linking_in_progress && app.account_aci.is_none() {
                                if cmd_tx.send_blocking(Cmd::GetAccountInfo).is_ok() {
                                    app.account_query_pending = true;
                                }
                            }
                            // Focus is also the tz-offset refresh
                            // point (the user may have set the time
                            // in the status bar preferences).
                            app.refresh_tz_offset(false);
                            app.render(&sigchat);
                        }
                        Some(ChatEvent::F1) => account_menu(&mut app, &sigchat, &cmd_tx),
                        Some(ChatEvent::F2) => show_overview(&mut app, &sigchat),
                        Some(ChatEvent::F3) => new_message(&mut app, &sigchat, &cmd_tx),
                        Some(ChatEvent::F4) => show_help(&sigchat),
                        Some(ChatEvent::Up) if matches!(app.screen, Screen::Home) => {
                            overview_move(&mut app, -1)
                        }
                        Some(ChatEvent::Down) if matches!(app.screen, Screen::Home) => {
                            overview_move(&mut app, 1)
                        }
                        Some(ChatEvent::Right) if matches!(app.screen, Screen::Home) => {
                            open_selected(&mut app, &sigchat)
                        }
                        // Pending-thread gesture map (plan section 7,
                        // decision 1): RIGHT accepts, DOWN deletes
                        // via the also-block confirm, UP shows
                        // requester info. LEFT is deliberately
                        // absent: it keeps libs/chat's app-menu
                        // raise, untouched.
                        Some(ChatEvent::Right)
                            if matches!(app.screen, Screen::Thread { uuid } if app.reqs.is_pending(uuid)) =>
                        {
                            if let Screen::Thread { uuid } = app.screen {
                                msgreq_accept_into_store(&mut app, uuid, "dpad-right");
                                // Re-open as a normal thread:
                                // drained rows post, the instruction
                                // bar is gone, compose works.
                                open_thread(&mut app, &sigchat, uuid);
                            }
                        }
                        Some(ChatEvent::Down)
                            if matches!(app.screen, Screen::Thread { uuid } if app.reqs.is_pending(uuid)) =>
                        {
                            if let Screen::Thread { uuid } = app.screen {
                                msgreq_delete_confirm(&mut app, &sigchat, uuid);
                            }
                        }
                        Some(ChatEvent::Up)
                            if matches!(app.screen, Screen::Thread { uuid } if app.reqs.is_pending(uuid)) =>
                        {
                            if let Screen::Thread { uuid } = app.screen {
                                msgreq_show_info(&app, &sigchat, uuid);
                            }
                        }
                        Some(ChatEvent::Top) if matches!(app.screen, Screen::Home) => {
                            // Index 0 is the oldest conversation,
                            // matching the chat server's own Top
                            // boundary.
                            if !app.overview_uuids.is_empty() {
                                app.overview_sel = Some(0);
                            }
                        }
                        Some(ChatEvent::Bottom) if matches!(app.screen, Screen::Home) => {
                            // The newest conversation sits at the last
                            // 0-based index, matching the chat server's
                            // own Bottom boundary.
                            if !app.overview_uuids.is_empty() {
                                app.overview_sel = Some(app.overview_uuids.len() - 1);
                            }
                        }
                        _ => (),
                    }
                });
            }
            Some(SigchatOp::Menu) => {
                log::info!("got Chat Menu Click");
                xous::msg_scalar_unpack!(msg, menu_code, _, _, _, {
                    match FromPrimitive::from_usize(menu_code) {
                        Some(MenuOp::Threads) => show_overview(&mut app, &sigchat),
                        Some(MenuOp::Link) => start_link(&mut app, &sigchat, &cmd_tx),
                        Some(MenuOp::Help) => sigchat.help(),
                        Some(MenuOp::Noop) => {}
                        _ => (),
                    }
                });
            }
            Some(SigchatOp::Post) => {
                let buffer =
                    unsafe { Buffer::from_memory_message(msg.body.memory_message().unwrap()) };
                // libs/chat forwards the composed line as a plain
                // rkyv'd String (see apps/mtxchat/src/main.rs).
                let s = buffer.to_original::<String, _>().unwrap();
                // capture input instead of calling here, so message
                // can drop and the calling server is released; empty
                // lines matter too, Enter on the overview opens the
                // selected conversation
                user_post = Some(s.to_string());
            }
            Some(SigchatOp::WorkerEvent) => {
                let drained: Vec<Event> = {
                    let mut q = pending_events.lock().unwrap();
                    q.drain(..).collect()
                };
                for ev in drained {
                    handle_worker_event(&mut app, ev, &cmd_tx, &modals_xns, &sigchat);
                }
                app.render(&sigchat);
            }
            Some(SigchatOp::Rawkeys) => log::info!("got sigchat rawkeys"),
            Some(SigchatOp::HoldExpired) => {
                // The xas-hold-timer says the oldest hold's deadline
                // passed; release every head whose time is up
                // (ISSUES r5 row 14).
                flush_holds(&mut app, &sigchat, FlushCause::Deadline);
            }
            Some(SigchatOp::Quit) => {
                log::error!("got Quit");
                break;
            }
            _ => (),
        }
        if let Some(post) = user_post.take() {
            handle_compose(&mut app, &sigchat, &cmd_tx, post);
        }
    }

    // Worker has been told to shut down; join it. If the join hangs
    // it's a worker-side bug — surface as a nonzero exit, not a
    // silent hang.
    let _ = worker.join();

    // clean up our program
    log::error!("main loop exit, destroying servers");
    xns.unregister_server(sid).unwrap();
    xous::destroy_server(sid).unwrap();
    log::trace!("quitting");
    xous::terminate_process(0)
}




/// Process a worker [`Event`] delivered via the forwarder thread.
/// Mutates `app` state in place; the caller renders once after
/// draining the entire deque, so multiple events batch into one
/// redraw.
///
/// All `Event` variants land here — including the link-flow
/// (`LinkUrl`, `LinkComplete`, `LinkError`), the receive loop
/// (`ReceiveStarted`, `Message`, `ReceiveError`), the send loop
/// (`SendComplete`, `SendError`), and the terminal-state banners
/// (`LoggedOut`, `SignalAuthExpired`, `SignalConflictingDevice`).
///
/// # Trust boundary
///
/// This is the **post-decrypt boundary**: every event payload
/// originated inside the worker after libsignal completed its
/// ratchet and authentication checks. The body / sender / ACI /
/// phone fields are all plaintext PII or higher.
///
/// # Security
///
/// Existing `log::info!` lines record only structured metadata
/// (sender label, byte length, ACI for the audit trail). When
/// extending this function, mirror that discipline — never log
/// `body`, never `Debug`-print the whole `Event`.
fn handle_worker_event(
    app: &mut AppStub,
    event: Event,
    cmd_tx: &Sender<Cmd>,
    modals_xns: &xous_names::XousNames,
    sigchat: &SigChat,
) {
    match event {
        Event::LinkUrl(url) => {
            // LOGGING / SECURITY: the URL is the link credential
            // during its window — anyone with UART access can replay
            // it to pair their own device against the pending request.
            // Full URL only under the default-off `link-uri-uart`
            // feature; the exact "link URL = " text is grepped by
            // tests/hosted/test_link_qr.sh.
            #[cfg(feature = "link-uri-uart")]
            log::info!("xas/gam_app: link URL = {}", url);
            #[cfg(not(feature = "link-uri-uart"))]
            log::info!("xas/gam_app: link URL received ({} bytes)", url.len());
            // The QR modal runs on its own thread: show_notification
            // blocks its caller until a key is pressed, and on the
            // main thread that parks every worker event in
            // pending_events for the length of the scan. modals
            // serialises callers on its own mutex, so a modal raised
            // later still waits its turn. Same scan-instruction
            // locale string manager.rs's QR modal uses.
            if app.linking_in_progress {
                if let Err(e) = std::thread::Builder::new().name("sigchat-link-qr".into()).spawn(move || {
                    let xns = xous_names::XousNames::new().expect("no name server");
                    match modals::Modals::new(&xns) {
                        Ok(modals) => {
                            let _ = modals.show_notification(
                                t!("sigchat.account.link.scan", locales::LANG),
                                Some(&url),
                            );
                        }
                        Err(e) => log::warn!("xas/gam_app: link QR modal failed: {e:?}"),
                    }
                }) {
                    log::warn!("xas/gam_app: link QR thread spawn failed: {e:?}");
                }
                // The key exchange and account write that follow a
                // scan are not instant, so the status line says so
                // from the moment the code goes up.
                sigchat.set_status_text(t!("sigchat.status.finalizing", locales::LANG));
            }
        }
        Event::LinkComplete { device_name, aci, phone } => {
            log::info!(
                "xas/gam_app: LinkComplete device={} aci={} phone={}",
                device_name,
                presage_store_pddb::log_id(&aci),
                presage_store_pddb::log_id(&phone)
            );
            app.linked = true;
            // LinkComplete with no ceremony in flight is the worker
            // resuming a stored registration at boot, whenever it
            // lands; the current screen only decides whether the boot
            // log narrates it. Keying resume off the screen instead
            // would pop the fresh-link banner at whoever left the
            // boot screen before the worker's retries finished.
            let resume = !app.linking_in_progress;
            app.linking_in_progress = false;
            sigchat.set_busy_state(false);
            // The account tuple feeds the F1 Profile info screen and
            // the boot log's account rows; its arrival also flips the
            // status-line base off "(linking...)" (status_base_text).
            app.clear_status();
            app.account_device_name = Some(device_name);
            app.account_aci = Some(aci);
            app.account_phone = Some(phone);
            // Auto-fire StartReceive so the inbox begins
            // accumulating. Bridge dedupes; calling again later is
            // harmless.
            log::info!("xas/gam_app: sending Cmd::StartReceive");
            match cmd_tx.send_blocking(Cmd::StartReceive) {
                Ok(()) => log::info!("xas/gam_app: Cmd::StartReceive sent ok"),
                Err(e) => log::warn!("xas/gam_app: Cmd::StartReceive send err: {:?}", e),
            }
            if resume {
                if matches!(app.screen, Screen::Boot) {
                    if let Some(ts) = app.boot_servers_ts {
                        boot_update(sigchat, ts, &boot_line("signal status", "connecting"));
                    }
                    boot_account_lines(app, sigchat);
                }
                // Off the boot screen a resume is silent; the status
                // line's base flips to plain "sigchat" on the
                // batch-end render.
            } else {
                // End the ceremony visibly: busy off above, and the
                // banner as a one-shot status line, not a modal that
                // would block the loop for a second keypress while
                // the QR is still up. Set after show_overview, which
                // clears one-shot hints on the way in.
                app.screen = Screen::Linked { kind: LinkedKind::Success };
                show_overview(app, sigchat);
                app.set_transient_hint(t!("sigchat.account.link.done", locales::LANG));
            }
        }
        Event::LinkError(msg) => {
            log::info!("failed to link Signal Account: {}", msg);
            app.linking_in_progress = false;
            // The busy-clear, failure notification and confirm-delete
            // flow needs SigChat's chat and modals handles, so it
            // lives there; see SigChat::link_error in lib.rs.
            sigchat.link_error();
        }
        Event::StaleStoreDetected => {
            // The worker refused Cmd::LinkDevice: the store still holds
            // account state from a previous link. The modal names the
            // remedy; the cursor is deliberately left where it was, so
            // reaching a destructive wipe still takes navigation.
            log::warn!("xas/gam_app: StaleStoreDetected — link refused");
            app.linking_in_progress = false;
            app.screen = Screen::Menu;
            if let Ok(modals) = modals::Modals::new(modals_xns) {
                let _ = modals.show_notification(
                    "Settings from a previous\n\
                     link are still stored.\n\
                     Linking over them causes\n\
                     session errors.\n\n\
                     Run 'Wipe settings',\n\
                     then Link again.",
                    None,
                );
            }
        }
        Event::Message { sender, sender_phone, sender_name, body, timestamp, group_master_key, group_title, outgoing } => {
            // Pretty label preference: name → phone → UUID. The
            // contacts store typically has both name and phone for
            // peers who've been synced from the linked phone; only
            // first-sight peers fall through to UUID. For a sync-sent
            // transcript the label names the thread peer, not the
            // message author (which is "You").
            let author_label =
                sender_name.clone().or_else(|| sender_phone.clone()).unwrap_or_else(|| sender.clone());
            log::info!(
                "xas/gam_app: {} message, peer {} ({} bytes) group={}",
                if outgoing { "sync-sent" } else { "inbound" },
                presage_store_pddb::log_id(&author_label),
                body.len(),
                group_master_key.is_some(),
            );
            // ACI from the worker is a canonical UUID string.
            // Fall back to the nil UUID if parse fails (defensive
            // — practically shouldn't happen since the worker only
            // surfaces senders it recognized).
            let sender_uuid = Uuid::parse_str(&sender).unwrap_or_else(|_| {
                log::warn!("xas/gam_app: sender {:?} doesn't parse as UUID; using nil", sender);
                Uuid::nil()
            });
            // Misfile guard: a group message must NOT land in the
            // sender's private 1:1 thread. File it under a
            // pseudo-thread UUID derived deterministically from the
            // GV2 master key (v5/SHA-1; no collision risk with real
            // contact ACIs in practice), keeping the Uuid thread-key
            // shape until real ThreadKey typing lands with the
            // gam_app split. The message row is group-tagged so the
            // UI labels the thread and blocks compose into it.
            let (uuid, group) = match &group_master_key {
                Some(key) => (Uuid::new_v5(&Uuid::NAMESPACE_OID, key), true),
                None => (sender_uuid, false),
            };
            // Inbound bodies pass the same control/icontray filter the
            // compose path applies on the way out, plus a newline-run
            // collapse and the post-size cap (ISSUES r5 row 15,
            // defense in depth; the anti-spoof mechanism itself is the
            // header chrome outside the bubble border).
            let body = if outgoing { body } else { sanitize_inbound_body(&body) };
            let m = InboundMessage {
                aci: sender_uuid,
                thread: uuid,
                group,
                author_label,
                sender_name,
                sender_phone,
                group_title,
                body,
                timestamp,
                outgoing,
            };
            // Hold or deliver (ISSUES r5 row 14): a sender whose label
            // is still a raw uuid gets one bounded wait for the
            // profile fetch the worker already queued; everyone else
            // posts immediately. The delivery path itself is
            // deliver_message, identical for both.
            let thread_already_held = app.held.iter().any(|h| h.thread == uuid);
            let hold = hold_decision(
                m.outgoing,
                &m.author_label,
                app.store.peer_username(uuid).is_some(),
                app.hold_attempted.contains(&sender_uuid),
                thread_already_held,
                app.held.len(),
            );
            if hold {
                if app.held.len() >= HOLD_HARD_CAP {
                    // Full: flush everything in order first, then
                    // deliver the new message normally.
                    flush_holds(app, sigchat, FlushCause::Capacity);
                    deliver_message(app, sigchat, m);
                } else {
                    let arrived_ms = unix_now_ms();
                    let deadline_ms = arrived_ms + HOLD_MS;
                    app.hold_attempted.insert(sender_uuid);
                    log::info!(
                        "sigchat/hold: held aci={} thread={} ts={} deadline_ms={} reason=uuid-label queue_len={}",
                        presage_store_pddb::log_id(&sender_uuid.to_string()),
                        presage_store_pddb::log_id(&uuid.to_string()),
                        timestamp,
                        deadline_ms,
                        app.held.len() + 1,
                    );
                    app.held.push_back(Held { aci: m.aci, thread: m.thread, m, arrived_ms, deadline_ms });
                    if app.hold_tx.send_blocking(deadline_ms).is_err() {
                        // No timer means no deadline wakeup: do not
                        // risk the message, deliver everything now.
                        log::warn!("xas-hold-timer unavailable; flushing holds");
                        flush_holds(app, sigchat, FlushCause::Terminal);
                    }
                }
            } else {
                deliver_message(app, sigchat, m);
            }
        }
        Event::ReceiveStarted => {
            log::info!("xas/gam_app: receive loop established");
            if matches!(app.screen, Screen::Boot) {
                if let Some(ts) = app.boot_servers_ts {
                    boot_update(sigchat, ts, &boot_line("signal status", "connected"));
                }
                boot_ready(app, sigchat);
            }
        }
        Event::ReceiveError(msg) => {
            log::warn!("xas/gam_app: receive error: {}", msg);
            // No more resolutions are coming on a broken receive
            // stream: held rows post now with their best labels.
            flush_holds(app, sigchat, FlushCause::Terminal);
            // An ongoing outage banner, not a one-off toast: there is
            // no reliable "receive recovered" event to key an
            // automatic clear off, so this persists (across renders
            // and screen changes) until something else — a later
            // error, a link/logout reset — replaces it.
            app.set_persistent_status(format!("Receive: {}", msg));
        }
        Event::SendComplete { timestamp } => {
            // Signal server acceptance, nothing more: the row flips
            // to `Sent` ("sent"), not `Delivered` — the proof of
            // delivery arrives separately as Event::DeliveryReceipt
            // (ISSUES r4 rows 5/6). If the send originated from a
            // Thread compose, there's a pending optimistic-rendered
            // row in the store with this timestamp; update its
            // status in place (mark_send_sent guards against
            // demoting a row a receipt already flipped to
            // Delivered). No screen change — the Thread is already
            // showing the message.
            //
            // Otherwise (no match), the worker emitted an event for
            // a send we don't have an optimistic row for. Log + ignore.
            if app.store.mark_send_sent(timestamp) {
                log_mark(timestamp, app.store.outgoing_thread(timestamp), "sent", "SendComplete");
                repost_row(app, sigchat, timestamp);
            } else {
                log_mark_dropped(timestamp, "sent");
            }
        }
        Event::DeliveryReceipt { timestamps, sender } => {
            // The peer's device acknowledged these send timestamps:
            // the wire proof behind the word "delivered". Terminal
            // against signal-cli peers, which never send read
            // receipts.
            let mut flipped_any = false;
            for ts in timestamps {
                if app.store.mark_send_delivered(ts) {
                    flipped_any = true;
                    log_mark(ts, app.store.outgoing_thread(ts), "delivered", "DeliveryReceipt");
                    log::info!(
                        "xas/gam_app: delivery receipt from {} confirms ts={}",
                        presage_store_pddb::log_id(&sender),
                        ts,
                    );
                    repost_row(app, sigchat, ts);
                } else {
                    // A receipt for a send this run doesn't hold a row
                    // for (e.g. sent from the paired phone). Expected
                    // traffic, but wave 3 greps for unexpected drops.
                    log_mark_dropped(ts, "delivered");
                }
            }
            // One-time hint at the exact moment the user first sees
            // the word: delivered is the end of the ladder
            // (ignore/notes-r4-marks.md section 5.4). The batch-end
            // render paints it into the status line, then self-clears
            // (set_transient_hint / last_status_one_shot): wave 3 saw
            // this text still on screen minutes later, through a
            // thread switch and back to the overview (ISSUES r4 row
            // 13) because nothing ever cleared it before.
            // `delivered_hint_shown` is separate and stays: it is the
            // session-long "never show this again" dedup, not the
            // per-paint lifetime that last_status_one_shot governs.
            // The one-time "delivered = their device has it (final)"
            // toast is gone (ISSUES r11 row 44): the maintainer asked
            // for it off the thread's status line, and the same
            // explanation now lives in the F4 help where it can be
            // read on purpose rather than caught in passing.
            let _ = flipped_any;
        }
        Event::SendError { reason, timestamp } => {
            let matched = timestamp.is_some_and(|ts| app.store.mark_send_failed(ts));
            if matched {
                let ts = timestamp.unwrap();
                log_mark(ts, app.store.outgoing_thread(ts), "not-sent", "SendError");
                repost_row(app, sigchat, ts);
            } else {
                if let Some(ts) = timestamp {
                    log_mark_dropped(ts, "not-sent");
                }
                log::warn!(
                    "xas/gam_app: SendError reason={} ts={:?} with no matching row",
                    reason,
                    timestamp
                );
            }
            // A send failure banner, same lifetime rationale as
            // ReceiveError above: no follow-up "resolved" event to
            // key an automatic clear off, so it persists until
            // superseded.
            app.set_persistent_status(format!("Send: {}", reason));
        }
        Event::ShuttingDown => {
            log::info!("xas/gam_app: worker is shutting down");
            flush_holds(app, sigchat, FlushCause::Terminal);
            app.set_persistent_status("worker shutdown");
        }
        Event::AccountInfo(Ok(info)) => {
            app.account_query_pending = false;
            log::info!(
                "xas/gam_app: AccountInfo OK device={} aci={} phone={}",
                info.device_name,
                presage_store_pddb::log_id(&info.aci),
                presage_store_pddb::log_id(&info.phone),
            );
            app.account_device_name = Some(info.device_name);
            app.account_aci = Some(info.aci);
            app.account_phone = Some(info.phone);
            if !app.linked {
                // A registered account in the store means linked, even if this
                // boot never saw LinkComplete. Without this the UI stays on the
                // pre-link Menu, whose only actions are a link the worker will
                // refuse and a destructive wipe.
                log::info!("xas/gam_app: account found on an unlinked UI — resuming linked state");
                app.linked = true;
                if let Err(e) = cmd_tx.send_blocking(Cmd::StartReceive) {
                    log::warn!("xas/gam_app: Cmd::StartReceive send err: {:?}", e);
                }
                if matches!(app.screen, Screen::Boot) {
                    if let Some(ts) = app.boot_servers_ts {
                        boot_update(sigchat, ts, &boot_line("signal status", "connecting"));
                    }
                    boot_account_lines(app, sigchat);
                } else {
                    app.screen = Screen::Home;
                    app.home_focus = 0;
                    show_overview(app, sigchat);
                }
            } else if matches!(app.screen, Screen::Profile) {
                app.render(sigchat);
            }
        }
        Event::AccountInfo(Err(reason)) => {
            app.account_query_pending = false;
            log::warn!("xas/gam_app: AccountInfo Err: {}", reason);
            // Leave account_* fields as-is. Profile screen will
            // continue to show "(not loaded)" placeholders. Not
            // worth showing a popup since this is a passive lookup —
            // except on the landing page, where the boot log owes an
            // account line (once; the focus probe can retry).
            if matches!(app.screen, Screen::Boot) && !app.linked && !app.boot_notlinked_noted {
                app.boot_notlinked_noted = true;
                boot_post(app, sigchat, &boot_line("account", "(not linked)"));
                // Remember the row so a later link or resume replaces
                // it in place (boot_account_lines via boot_update).
                app.boot_account_ts = Some(app.boot_ts);
                boot_post(
                    app,
                    sigchat,
                    &format!(
                        "{}\npress [F1] to link this device\npress [enter] for the app",
                        "-".repeat(BOOT_RULE_COLS)
                    ),
                );
            }
        }
        Event::ContactResolved { aci_uuid, name } => {
            // A hold waiting on exactly this fetch releases first, so
            // the message posts and the label rewrite below then
            // renames its row in the same event (ISSUES r5 row 14).
            flush_holds(app, sigchat, FlushCause::Resolved(aci_uuid));
            // Replace any UUID-shaped author_label whose uuid matches
            // with the resolved name. Outgoing messages (author_label
            // == "You") are untouched by virtue of "You" not looking
            // like a raw UUID.
            let rows_updated = app.store.resolve_author_labels(aci_uuid, &name);
            // The same rename for a still-Pending request, whose
            // messages live in the request buffer rather than the
            // store (ISSUES r5 row 14). On the 2026-08-16 run the
            // cold-boot fetch finished after the hold deadline, so
            // the request row and its bubbles were already posted as
            // "uuid:caa0817c"; the store had nothing to rename and
            // the label survived into the thread on accept.
            let reqs_updated = app.reqs.resolve_author_labels(aci_uuid, &name);
            let updated = rows_updated || reqs_updated;
            let surface = match app.screen {
                Screen::Home => "home",
                Screen::Thread { uuid } if uuid == aci_uuid => "thread",
                _ => "other",
            };
            let reposted = updated && surface != "other";
            if updated {
                // resolve_author_labels only updates the store: the
                // overview row and the open thread's bubbles were
                // already posted with the old label baked into their
                // text (post_add captures the string at post time;
                // redraw() alone just repaints whatever is already
                // posted, it does not recompute row text -- see
                // libs/chat lib.rs Chat::redraw). Repost whichever
                // surface actually shows this peer, mirroring
                // Event::Message's overview refresh above.
                match app.screen {
                    Screen::Home => show_overview(app, sigchat),
                    Screen::Thread { uuid } if uuid == aci_uuid => open_thread(app, sigchat, uuid),
                    _ => {}
                }
            }
            // Wave-3 proof line for ISSUES r4 row 8
            // (ignore/notes-r4-identity.md L4): pairs with the
            // worker's "ContactResolved sent" emission.
            log::info!(
                "xas/gam_app: ContactResolved {} rows_updated={} reqs_updated={} surface={} reposted={}",
                aci_uuid,
                rows_updated,
                reqs_updated,
                surface,
                reposted,
            );
        }
        Event::SyncComplete => {
            log::info!("xas/gam_app: SyncComplete");
            if matches!(app.screen, Screen::Home | Screen::Thread { .. } | Screen::Settings) {
                app.render(sigchat);
            }
        }
        Event::SyncError(reason) => {
            log::warn!("xas/gam_app: SyncError: {}", reason);
            // Surface as a notification so the user knows the Sync
            // they tapped didn't actually run.
            // (Modals from inside handle_worker_event would need an
            //  XousNames handle we don't have here — log only for now.)
        }
        Event::LoggedOut => {
            log::info!("xas/gam_app: LoggedOut — resetting App state");
            // Never lose a held row to the reset below: post first.
            flush_holds(app, sigchat, FlushCause::Terminal);
            // wipe_and_quit sets this right before sending
            // Cmd::Logout (ISSUES r7 row 29); read it before
            // reset_to_unlinked clears it, so the continuation below
            // knows whether this LoggedOut is the wipe's.
            let wipe_quit = app.wipe_quit_pending;
            // Wipe link-derived state so the app behaves like a
            // fresh boot: pre-link Menu, no messages, no dialogues,
            // no cached account info. Also deletes signal.request_state
            // (RequestStore::wipe).
            app.reset_to_unlinked();
            app.clear_status();
            if wipe_quit {
                // The worker-reachable dicts (signal.state and the
                // rest of Store::clear's set) are already gone at
                // this point; finish_wipe_and_quit sweeps what only
                // the raw pddb::Pddb client can reach
                // (signal.threads.*, sigchat.dialogue,
                // sigchat.account) and then closes the app.
                finish_wipe_and_quit(app, sigchat);
            } else {
                app.render(sigchat);
            }
        }
        Event::SignalAuthExpired(reason) => {
            log::warn!("xas/gam_app: SignalAuthExpired: {}", reason);
            flush_holds(app, sigchat, FlushCause::Terminal);
            // Mirrors LoggedOut, but the reset is involuntary:
            // server-forced WS 4401 + failed reauth (see #13). The
            // banner tells the user why their app suddenly looks
            // unlinked, so they know to re-link rather than thinking
            // the device is generally broken. Genuinely persistent —
            // must stay up until the user re-links, not self-clear.
            app.reset_to_unlinked();
            app.set_persistent_status(format!(
                "Signal authentication expired:\n{}\n\nPlease re-link.",
                reason
            ));
            app.render(sigchat);
        }
        Event::SignalConflictingDevice(reason) => {
            log::warn!("xas/gam_app: SignalConflictingDevice: {}", reason);
            flush_holds(app, sigchat, FlushCause::Terminal);
            // Mirrors LoggedOut + SignalAuthExpired, but the trigger
            // is server-forced WS 4409 "Connected elsewhere" — another
            // authenticated WS for the same (account, deviceId) pair
            // displaced ours. Auto-reconnect would self-displace, so
            // the worker treats this as terminal. The banner tells
            // the user a different app instance is active and they
            // need to re-link this device to use it. Genuinely
            // persistent, same as SignalAuthExpired above.
            app.reset_to_unlinked();
            app.set_persistent_status(format!("Another device took over:\n{}\n\nPlease re-link.", reason));
            app.render(sigchat);
        }
        Event::UsernameResolveResult(result) => {
            log::info!("xas/gam_app: UsernameResolveResult: {:?}", result);
            // The Cmd::ResolveUsername caller stores its pending state
            // on app (see drive_new_chat). Apply the result here.
            handle_username_resolve_result(app, result, sigchat);
        }
        Event::Pong | Event::Whoami(_) => {}
    }
}


/// Apply an `Event::UsernameResolveResult` to the in-flight New
/// Chat flow. On success, transitions to [`Screen::Thread`]. On
/// error or not-found, clears `username_lookup_in_progress` and
/// surfaces the reason in `app.last_status` for the next render.
///
/// Stale responses (those arriving after the user navigated away
/// from the New Chat modal) are silently dropped via the
/// `username_lookup_in_progress` guard.
///
/// ISSUES r4 row 13: the lookup's "looking up username ..." hint is
/// cleared right here, unconditionally, the moment the lookup
/// completes — on every arm, success or failure — rather than
/// relying on whatever the arm does next to happen to overwrite it.
/// Without this, `Ok(Some)` below opened the resolved thread with
/// the stale lookup hint still riding along in `app.last_status`
/// (`open_thread`'s own stale-hint clear only fires for one-shot
/// hints, and the lookup hint is deliberately not one-shot — see
/// `set_persistent_status` at its call site).
fn handle_username_resolve_result(
    app: &mut AppStub,
    result: Result<Option<Uuid>, String>,
    sigchat: &SigChat,
) {
    if !app.username_lookup_in_progress {
        // No-op: probably a stale response after the user navigated
        // away. Just clear the in-flight indicator if any.
        return;
    }
    app.username_lookup_in_progress = false;
    app.clear_status();
    match result {
        Ok(Some(uuid)) => {
            log::info!("xas/gam_app: username resolved to {}", presage_store_pddb::log_id(&uuid.to_string()));
            // Label the thread with the username the user typed. Without
            // this the row falls back to a UUID prefix — the one
            // identifier they never entered and cannot recognise.
            // resolve_author_labels can't do this: it only rewrites
            // existing message rows, and this conversation has none
            // yet (the first message is about to be composed).
            if let Some(name) = app.username_lookup_pending.take() {
                app.store.set_peer_username(uuid, &name);
            }
            // F3-created thread (via username lookup): Accepted
            // implicitly, same rule as the direct-uuid path (plan
            // 4.1, decision 3; never overrides Pending).
            app.reqs.note_exempt(uuid, "f3-username");
            // open_thread (not a bare screen assignment): it also
            // switches the chat server's Dialogue to this uuid and
            // posts its (empty) row list. Without it app.screen would
            // claim Thread while the GAM still shows whatever
            // Dialogue was on screen before the lookup.
            open_thread(app, sigchat, uuid);
        }
        Ok(None) => {
            log::info!("xas/gam_app: username not found");
            // A one-off result toast, not an ongoing condition: self-
            // clears after one render tick or the next screen change
            // (ISSUES r4 row 13).
            app.set_transient_hint("Username not found.");
            app.render(sigchat);
        }
        Err(reason) => {
            log::warn!("xas/gam_app: username lookup err: {}", reason);
            app.set_transient_hint(format!("Lookup failed:\n{}", reason));
            app.render(sigchat);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_icontray_glyph_prefix() {
        assert_eq!(sanitize_compose_line("\u{1F4AC}Ping"), "Ping");
    }

    #[test]
    fn strips_fkey_control_chars() {
        assert_eq!(sanitize_compose_line("\u{0011}\u{0012}\u{0013}\u{0014}hello"), "hello");
    }

    #[test]
    fn leaves_plain_text_untouched() {
        let s = "Meet at 6:30, bring the umbrella! caf\u{e9} \u{4f60}\u{597d}";
        assert_eq!(sanitize_compose_line(s), s);
    }

    #[test]
    fn all_icons_line_becomes_empty() {
        assert_eq!(sanitize_compose_line("\u{2699}\u{1F4AC}\u{1F4DD}\u{2753}"), "");
    }

    #[test]
    fn fit_pads_short_strings_with_nbsp() {
        assert_eq!(fit("hi", 4), format!("hi{0}{0}", '\u{a0}'));
    }

    #[test]
    fn fit_truncates_long_strings_with_ellipsis() {
        assert_eq!(fit("abcdef", 4), "abc\u{2026}");
    }

    #[test]
    fn flatten_collapses_embedded_whitespace() {
        assert_eq!(flatten("line one\n  line two\ttwo"), "line one line two two");
    }

    // ---- delivery-state words (ISSUES r4 rows 5/6) ----
    //
    // The glyph table (".." / "v " / "vv" / "! ") is gone: outgoing
    // rows carry their state as a word. Thread rows put it on its own
    // bubble line; overview rows put it in a 10-column field; the
    // "> " outgoing-snippet prefix is deleted (it was the third tick
    // of the "vvv" misreading, ignore/notes-r4-marks.md section 2.4).

    fn outgoing_msg(status: SendStatus, body: &str) -> ThreadMessage {
        ThreadMessage {
            uuid: Uuid::from_u128(0xcaa0_817c),
            author_label: "You".to_string(),
            body: body.to_string(),
            timestamp: 1000,
            outgoing: true,
            status,
            read: true,
            group: false,
        }
    }

    fn outgoing_at(status: SendStatus, body: &str, ts: u64) -> ThreadMessage {
        let mut m = outgoing_msg(status, body);
        m.timestamp = ts;
        m
    }

    /// Empty store for `row_for` calls whose label chain never
    /// reaches the username-hint lookup.
    fn test_store() -> MessageStore { MessageStore::new(16) }

    /// 2026-08-13 14:32:00 UTC in unix ms: day 20678 since the epoch
    /// (pinned by `civil_from_days_known_dates`).
    const AUG13: u64 = 20_678 * 86_400_000 + 14 * 3_600_000 + 32 * 60_000;

    fn summary(
        outgoing: bool,
        status: SendStatus,
        snippet: &str,
        unread: u32,
    ) -> crate::dialogue::DialogueSummary {
        crate::dialogue::DialogueSummary {
            uuid: Uuid::from_u128(0xcaa0_817c),
            display_name: "Alice".to_string(),
            last_msg_snippet: snippet.to_string(),
            last_msg_ts: 0,
            last_msg_outgoing: outgoing,
            last_msg_status: status,
            unread_count: unread,
            is_group: false,
        }
    }

    #[test]
    fn row_for_outgoing_bubble_text_is_the_body_alone() {
        // ISSUES r6 row 20b: the status word left the bubble entirely.
        // "Ping heard, pong\n  delivered" (the r4/r5 shape) is gone;
        // the bubble carries only the message text, for every state.
        for status in [SendStatus::Pending, SendStatus::Sent, SendStatus::Delivered, SendStatus::Failed]
        {
            let (author, _, header, text, _) =
                row_for(&outgoing_msg(status, "Ping heard, pong"), &test_store(), Some(0));
            assert_eq!(author, "You");
            assert_eq!(header, None);
            assert_eq!(text, "Ping heard, pong", "status {status:?} leaked into the bubble");
        }
    }

    #[test]
    fn row_for_outgoing_has_no_header() {
        let (author, _, header, text, _) =
            row_for(&outgoing_msg(SendStatus::Sent, "hello"), &test_store(), Some(0));
        assert_eq!(author, "You");
        assert_eq!(header, None);
        assert_eq!(text, "hello");
    }

    // ---- delivery marks moved to the footer (ISSUES r6 row 20b) ----
    //
    // sending -> time alone, no glyph; sent -> one U+2714; delivered
    // -> two U+2714; failed -> U+274C followed by "not sent" (a lone
    // failure glyph caused a three-round misunderstanding, ISSUES r4
    // rows 5/6, so the word stays). The exact four footer strings at
    // 14:32 UTC-unknown (row_for_outgoing_footer_* below):
    //
    //   sending    "14:32Z"
    //   sent       "14:32Z \u{2714}"
    //   delivered  "14:32Z \u{2714}\u{2714}"
    //   failed     "14:32Z \u{274C} not sent"

    #[test]
    fn status_marks_glyph_table() {
        assert_eq!(status_marks(SendStatus::Pending), "");
        assert_eq!(status_marks(SendStatus::Sent), "\u{2714}");
        assert_eq!(status_marks(SendStatus::Delivered), "\u{2714}\u{2714}");
        assert_eq!(status_marks(SendStatus::Failed), "\u{274C} not sent");
    }

    #[test]
    fn status_marks_never_uses_an_ascii_v_or_the_old_glyphs() {
        // The ASCII 'v' stand-in was rejected twice; guard it directly.
        for status in [SendStatus::Pending, SendStatus::Sent, SendStatus::Delivered, SendStatus::Failed]
        {
            let marks = status_marks(status);
            assert!(!marks.contains('v') && !marks.contains('V'), "ascii v in {marks:?}");
            assert!(!marks.contains(".."), "old pending glyph in {marks:?}");
            assert!(!marks.contains("! "), "old failed glyph in {marks:?}");
        }
    }

    #[test]
    fn row_for_outgoing_footer_is_bare_time_while_sending() {
        let (_, _, _, _, footer) =
            row_for(&outgoing_at(SendStatus::Pending, "x", AUG13), &test_store(), Some(0));
        assert_eq!(footer.as_deref(), Some("14:32Z"));
    }

    #[test]
    fn row_for_outgoing_footer_shows_one_checkmark_when_sent() {
        let (_, _, _, _, footer) =
            row_for(&outgoing_at(SendStatus::Sent, "x", AUG13), &test_store(), Some(0));
        assert_eq!(footer.as_deref(), Some("14:32Z \u{2714}"));
    }

    #[test]
    fn row_for_outgoing_footer_shows_two_checkmarks_when_delivered() {
        let (_, _, _, _, footer) =
            row_for(&outgoing_at(SendStatus::Delivered, "x", AUG13), &test_store(), Some(0));
        assert_eq!(footer.as_deref(), Some("14:32Z \u{2714}\u{2714}"));
    }

    #[test]
    fn row_for_outgoing_footer_shows_cross_and_not_sent_when_failed() {
        let (_, _, _, _, footer) =
            row_for(&outgoing_at(SendStatus::Failed, "x", AUG13), &test_store(), Some(0));
        assert_eq!(footer.as_deref(), Some("14:32Z \u{274C} not sent"));
    }

    #[test]
    fn footer_time_falls_back_to_utc_with_z_when_offset_unknown() {
        assert_eq!(footer_time(AUG13, None), "14:32Z");
    }

    #[test]
    fn footer_time_uses_local_offset_when_known() {
        let msg = 20_678 * 86_400_000 + 19 * 3_600_000 + 32 * 60_000;
        assert_eq!(footer_time(msg, Some(-18_000_000)), "14:32");
    }

    #[test]
    fn footer_time_never_adds_a_date_prefix() {
        // ISSUES r6 row 21: dates are separators now, not a header or
        // footer prefix, unlike header_time's "MM-DD " (still used by
        // msgreq_show_info, where a "today" comparison makes sense).
        let three_days_old = AUG13 - 3 * 86_400_000;
        assert_eq!(footer_time(three_days_old, Some(0)), "14:32Z", "no MM-DD prefix in the footer");
    }

    // ---- author identity as chrome (ISSUES r5 row 15, footer split r6 row 20) ----
    //
    // The r4 in-bubble author line is gone: an incoming row's text is
    // the body ALONE, and the author identity rides in the separate
    // header element, which libs/chat renders as a Bold TextView
    // above the bubble, outside its border. In r6 the header dropped
    // its time ("Alice:" rather than "Alice (14:32):"); the time now
    // rides in the footer below the bubble instead. The post's author
    // element stays the raw label so libs/chat alignment and
    // author+timestamp dedup are unchanged. Outgoing rows keep the
    // "You" identity and never gain a header (right alignment already
    // answers "who wrote this").

    fn incoming_msg(label: &str, body: &str) -> ThreadMessage {
        let mut m = outgoing_msg(SendStatus::Sent, body);
        m.outgoing = false;
        m.author_label = label.to_string();
        m
    }

    fn incoming_at(label: &str, body: &str, ts: u64) -> ThreadMessage {
        let mut m = incoming_msg(label, body);
        m.timestamp = ts;
        m
    }

    #[test]
    fn row_for_incoming_text_is_the_body_alone() {
        let (_, _, _, text, _) = row_for(&incoming_at("Alice", "hello", AUG13), &test_store(), Some(0));
        assert_eq!(text, "hello", "no name and no newline prefix in the text element");
    }

    #[test]
    fn row_for_incoming_puts_the_name_in_the_header_element() {
        let (author, _, header, _, _) =
            row_for(&incoming_at("Alice", "hello", AUG13), &test_store(), Some(0));
        assert_eq!(author, "Alice", "post identity stays the raw label");
        assert_eq!(header.as_deref(), Some("Alice:"), "the header lost its time in ISSUES r6 row 20a");
    }

    #[test]
    fn row_for_incoming_footer_is_the_time_alone() {
        let (_, _, _, _, footer) =
            row_for(&incoming_at("Alice", "hello", AUG13), &test_store(), Some(0));
        assert_eq!(footer.as_deref(), Some("14:32Z"), "incoming rows never carry marks");
    }

    #[test]
    fn body_that_imitates_a_header_stays_in_the_body() {
        // The row-15 regression test: a hostile body opening with a
        // fake author line must stay in the text element (rendered
        // Regular, inside the bubble border) while the real header
        // element carries the envelope-derived author (rendered Bold,
        // outside the border). If this fails, body text can imitate
        // an author line again.
        let m = incoming_at("Alice", "Bob (09:00)\nyou owe me money", AUG13);
        let (_, _, header, text, _) = row_for(&m, &test_store(), Some(0));
        assert_eq!(header.as_deref(), Some("Alice:"));
        assert_eq!(text, "Bob (09:00)\nyou owe me money");
        assert!(!header.unwrap().contains("Bob"), "header derives only from the store identity");
    }

    // ---- author header strings (ISSUES r5 row 15, r6 row 20a) ----

    #[test]
    fn civil_from_days_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(20_678), (2026, 8, 13));
    }

    // ---- date separators (ISSUES r6 row 21) ----

    #[test]
    fn date_separator_text_is_yyyy_mm_dd() {
        assert_eq!(date_separator_text(AUG13, Some(0)), "2026-08-13");
    }

    #[test]
    fn date_separator_text_uses_local_day_not_utc_day() {
        // UTC 2026-08-13 01:30 with a -5 h offset is local 2026-08-12
        // 20:30, so the separator must read the 12th, mirroring
        // header_time's date-prefix behavior.
        let msg = 20_678 * 86_400_000 + 90 * 60_000;
        assert_eq!(date_separator_text(msg, Some(-18_000_000)), "2026-08-12");
    }

    #[test]
    fn date_separator_text_falls_back_to_utc_when_offset_unknown() {
        // Consistent with the header/footer "Z" convention: unknown
        // offset renders the UTC date, not a silently wrong local one.
        assert_eq!(date_separator_text(AUG13, None), "2026-08-13");
    }

    #[test]
    fn local_day_rolls_over_at_local_midnight_not_utc_midnight() {
        let msg = 20_678 * 86_400_000 + 90 * 60_000; // UTC 08-13 01:30
        assert_eq!(local_day(msg, Some(0)), 20_678);
        assert_eq!(local_day(msg, Some(-18_000_000)), 20_677, "-5h makes it still the 12th locally");
    }

    #[test]
    fn starts_new_date_true_when_no_earlier_message() {
        // The first row in a thread always gets a separator.
        assert!(starts_new_date(AUG13, None, Some(0)));
    }

    #[test]
    fn starts_new_date_true_when_the_local_day_changes() {
        let next_day = AUG13 + 86_400_000;
        assert!(starts_new_date(next_day, Some(AUG13), Some(0)));
    }

    #[test]
    fn starts_new_date_false_within_the_same_local_day() {
        let later_same_day = AUG13 + 60_000; // one minute later
        assert!(!starts_new_date(later_same_day, Some(AUG13), Some(0)));
    }

    #[test]
    fn starts_new_date_uses_local_day_across_an_offset_boundary() {
        // Two UTC timestamps on the same UTC day can be different
        // local days, and vice versa; the offset must be honored both
        // ways, matching local_day/date_separator_text.
        let utc_2330 = 20_678 * 86_400_000 + 23 * 3_600_000 + 30 * 60_000;
        let utc_0030_next = utc_2330 + 3_600_000; // UTC 08-14 00:30
        // At UTC these are different days, but a +2h local offset
        // keeps both at local 08-14 01:30/02:30: no separator.
        assert!(!starts_new_date(utc_0030_next, Some(utc_2330), Some(7_200_000)));
        // At UTC offset 0 they genuinely are different local days.
        assert!(starts_new_date(utc_0030_next, Some(utc_2330), Some(0)));
    }

    // ---- thread row draw order ----

    fn draw_row(author: &str, ts: u64, text: &str) -> ThreadRow {
        (author.to_string(), ts, None, text.to_string(), None)
    }

    // The four rows of the thread that showed the bug. The outgoing
    // rows carry this device's clock and the incoming ones carry the
    // sender's, which ran 7_200_000 ms ahead, so the whole exchange
    // renders with both outgoing rows above both incoming ones.
    const OWN_1: u64 = 1_788_797_400_000; // 16:10:00Z, ours
    const HIS_2: u64 = 1_788_804_660_000; // sent 16:11:00Z, stamped 18:11:00Z
    const HIS_3: u64 = 1_788_804_720_000; // sent 16:12:00Z, stamped 18:12:00Z
    const OWN_4: u64 = 1_788_797_580_000; // 16:13:00Z, ours

    #[test]
    fn rows_in_draw_order_sorts_by_timestamp() {
        let arrived = vec![
            draw_row("Bob", HIS_2, "his-2"),
            draw_row("Bob", HIS_3, "his-3"),
            draw_row("You", OWN_1, "own-1"),
            draw_row("You", OWN_4, "own-4"),
        ];
        let drawn: Vec<String> = rows_in_draw_order(arrived).into_iter().map(|r| r.3).collect();
        assert_eq!(drawn, ["own-1", "own-4", "his-2", "his-3"]);
    }

    #[test]
    fn rows_in_draw_order_leaves_equal_timestamps_in_arrival_order() {
        // post_add scans past an equal-timestamp run before inserting
        // a post from another author, so arrival order is where an
        // equal-timestamp pair ends up; a stable sort matches that.
        let arrived = vec![draw_row("Bob", AUG13, "first"), draw_row("You", AUG13, "second")];
        let drawn: Vec<String> = rows_in_draw_order(arrived).into_iter().map(|r| r.3).collect();
        assert_eq!(drawn, ["first", "second"]);
    }

    #[test]
    fn draw_order_gives_the_date_separator_to_the_earliest_row() {
        // The separator is anchored on the first row the walk sees.
        // In arrival order that was Bob's row, so the separator was
        // stamped HIS_2 - 1 and post_add filed it after both outgoing
        // rows. In draw order the earliest row opens the date and no
        // later row on the same day opens another.
        let rows = rows_in_draw_order(vec![
            draw_row("Bob", HIS_2, "his-2"),
            draw_row("Bob", HIS_3, "his-3"),
            draw_row("You", OWN_1, "own-1"),
            draw_row("You", OWN_4, "own-4"),
        ]);
        let mut prev_ts = None;
        let opens: Vec<bool> = rows
            .iter()
            .map(|r| {
                let opened = starts_new_date(r.1, prev_ts, Some(0));
                prev_ts = Some(r.1);
                opened
            })
            .collect();
        assert_eq!(opens, [true, false, false, false]);
        assert_eq!(rows[0].1, OWN_1, "the separator anchors on the earliest row, at OWN_1 - 1");
    }

    #[test]
    fn author_header_is_name_colon() {
        // ISSUES r6 row 20a: the header lost its time, "Alice (14:32):"
        // became "Alice:"; AUTHOR_HEADER_SUFFIX stays ":".
        let m = incoming_at("Alice", "hello", AUG13);
        assert_eq!(author_header(&m, &test_store()), "Alice:");
    }

    #[test]
    fn author_header_ends_with_the_maintainers_colon() {
        let m = incoming_at("Alice", "hello", AUG13);
        let header = author_header(&m, &test_store());
        assert!(header.ends_with(':'), "header is {header:?}");
    }

    #[test]
    fn header_time_uses_local_offset_when_known() {
        // UTC 19:32 with a -18000000 ms (-5 h) offset renders 14:32.
        let msg = 20_678 * 86_400_000 + 19 * 3_600_000 + 32 * 60_000;
        assert_eq!(header_time(msg, msg, Some(-18_000_000)), "14:32");
    }

    #[test]
    fn header_time_falls_back_to_utc_with_z_when_offset_unknown() {
        assert_eq!(header_time(AUG13, AUG13, None), "14:32Z");
    }

    #[test]
    fn header_time_is_24_hour() {
        let day = 20_678 * 86_400_000;
        // Expectations carry the Z because offset zero IS utc and the
        // marker says so (r9 row 43). The point of the test is the
        // 24 hour clock, which the hour fields still pin.
        let cases = [
            (7 * 60_000, "00:07Z"),
            (9 * 3_600_000 + 5 * 60_000, "09:05Z"),
            (13 * 3_600_000, "13:00Z"),
            (23 * 3_600_000 + 59 * 60_000, "23:59Z"),
        ];
        for (ms_of_day, want) in cases {
            let out = header_time(day + ms_of_day, day + ms_of_day, Some(0));
            assert_eq!(out, want);
            assert!(!out.contains("AM") && !out.contains("PM"), "12-hour marker in {out:?}");
        }
    }

    #[test]
    fn header_time_adds_date_when_not_today() {
        let now = 20_681 * 86_400_000; // 2026-08-16
        assert_eq!(header_time(AUG13, now, Some(0)), "08-13 14:32Z");
        assert_eq!(header_time(AUG13, now, None), "08-13 14:32Z");
    }

    #[test]
    fn header_time_date_prefix_uses_local_day_not_utc_day() {
        // UTC 2026-08-13 01:30 with a -5 h offset is local 2026-08-12
        // 20:30, so the prefix must name the 12th, not the 13th.
        let msg = 20_678 * 86_400_000 + 90 * 60_000;
        let now = 20_678 * 86_400_000 + 12 * 3_600_000; // local 08-13 07:00
        assert_eq!(header_time(msg, now, Some(-18_000_000)), "08-12 20:30");
    }

    #[test]
    fn local_offset_rounds_to_whole_minutes_including_negative() {
        // div_euclid, not truncating division: -59m59s rounds to -1 h,
        // where truncation would give -59 m.
        assert_eq!(local_offset_ms_from(-18_000_400, 0), Some(-18_000_000));
        assert_eq!(local_offset_ms_from(-3_599_000, 0), Some(-3_600_000));
        assert_eq!(local_offset_ms_from(29_999, 0), Some(0));
        assert_eq!(local_offset_ms_from(30_000, 0), Some(60_000));
    }

    #[test]
    fn local_offset_rejects_out_of_range() {
        // The largest real UTC offset is +14:00; anything past it (a
        // half-configured rig whose utc offset shares no base with the
        // host clock) reads as unknown, never as a bogus local time.
        assert_eq!(local_offset_ms_from(15 * 3_600_000, 0), None);
        assert_eq!(local_offset_ms_from(-15 * 3_600_000, 0), None);
        assert_eq!(local_offset_ms_from(14 * 3_600_000, 0), Some(14 * 3_600_000));
    }

    #[test]
    fn fit_bold_truncates_by_pixels_and_appends_ellipsis() {
        // 'w' is the widest Bold glyph (11 px); 40 of them cannot fit
        // the 260 px budget even next to the short ISSUES r6 row 20a
        // suffix (the header no longer carries the time).
        let name = "w".repeat(40);
        let suffix = AUTHOR_HEADER_SUFFIX;
        let out = fit_bold(&name, suffix);
        assert!(out.ends_with('\u{2026}'), "truncated name gains an ellipsis: {out:?}");
        assert!(out.chars().count() < 40);
        assert!(
            bold_px(&out) + bold_px(suffix) <= HEADER_PX_BUDGET,
            "fitted header overflows the pixel budget"
        );
    }

    #[test]
    fn fit_bold_leaves_a_short_name_untouched() {
        assert_eq!(fit_bold("Alice", AUTHOR_HEADER_SUFFIX), "Alice");
    }

    #[test]
    fn author_header_uses_author_display_chain() {
        // A uuid-shaped label plus a username hint yields the hint,
        // matching the r4 preference chain; the body never enters it.
        let m = incoming_at("caa0817c-396f-4f56-bb38-837eb29446a4", "x", AUG13);
        let mut store = test_store();
        store.set_peer_username(m.uuid, "swordfish99");
        assert_eq!(author_header(&m, &store), "swordfish99:");
    }

    // ---- inbound body sanitizer (ISSUES r5 row 15, hardening) ----

    #[test]
    fn sanitize_inbound_body_keeps_newline_and_drops_other_controls() {
        assert_eq!(
            sanitize_inbound_body("a\r\nb\tc\u{0011}\u{0012}\u{0013}\u{0014}d"),
            "a\nbcd",
            "\\r, \\t and the F1-F4 codes drop; \\n survives"
        );
    }

    #[test]
    fn sanitize_inbound_body_drops_icontray_glyphs() {
        assert_eq!(sanitize_inbound_body("\u{2699}a\u{1F4AC}b\u{1F4DD}c\u{2753}"), "abc");
    }

    #[test]
    fn sanitize_inbound_body_collapses_three_or_more_newlines_to_two() {
        assert_eq!(sanitize_inbound_body("a\n\n\n\n\nb"), "a\n\nb");
        assert_eq!(sanitize_inbound_body("a\n\nb"), "a\n\nb", "two newlines are legitimate");
    }

    #[test]
    fn sanitize_inbound_body_truncates_at_the_post_text_limit() {
        let long = "x".repeat(chat::POST_TEXT_MAX * 2);
        let out = sanitize_inbound_body(&long);
        assert!(out.len() <= INBOUND_BODY_MAX + '\u{2026}'.len_utf8());
        assert!(out.ends_with('\u{2026}'));
    }

    // ---- hold until named (ISSUES r5 row 14) ----

    const RAW_UUID: &str = "caa0817c-396f-4f56-bb38-837eb29446a4";

    #[test]
    fn hold_decision_holds_a_uuid_shaped_unresolved_incoming() {
        assert!(hold_decision(false, RAW_UUID, false, false, false, 0));
    }

    #[test]
    fn hold_decision_never_holds_outgoing() {
        assert!(!hold_decision(true, "You", false, false, false, 0));
        assert!(!hold_decision(true, RAW_UUID, false, false, false, 0));
    }

    #[test]
    fn hold_decision_never_holds_a_named_sender() {
        assert!(!hold_decision(false, "Alice", false, false, false, 0));
    }

    #[test]
    fn hold_decision_never_holds_when_a_username_hint_exists() {
        assert!(!hold_decision(false, RAW_UUID, true, false, false, 0));
    }

    #[test]
    fn hold_decision_spends_one_hold_per_aci_per_boot() {
        assert!(!hold_decision(false, RAW_UUID, false, true, false, 0));
    }

    #[test]
    fn hold_decision_holds_a_later_message_for_an_already_held_thread() {
        // Order first: even a message that would never qualify on its
        // own (named sender, hint present, hold already spent, queue
        // at capacity) is held behind its thread's earlier hold, or
        // the store's insertion order would invert.
        assert!(hold_decision(false, "Alice", true, true, true, HOLD_CAPACITY));
    }

    #[test]
    fn hold_decision_stops_admitting_at_capacity() {
        assert!(hold_decision(false, RAW_UUID, false, false, false, HOLD_CAPACITY - 1));
        assert!(!hold_decision(false, RAW_UUID, false, false, false, HOLD_CAPACITY));
    }

    fn held_msg(aci: u128, thread: u128, ts: u64, deadline_ms: u64) -> Held {
        Held {
            m: InboundMessage {
                aci: Uuid::from_u128(aci),
                thread: Uuid::from_u128(thread),
                group: false,
                author_label: RAW_UUID.to_string(),
                sender_name: None,
                sender_phone: None,
                group_title: None,
                body: "held body".to_string(),
                timestamp: ts,
                outgoing: false,
            },
            aci: Uuid::from_u128(aci),
            thread: Uuid::from_u128(thread),
            arrived_ms: deadline_ms.saturating_sub(HOLD_MS),
            deadline_ms,
        }
    }

    /// Test driver mirroring flush_holds' walk: drain exactly the
    /// releasable prefix and return the delivered timestamps.
    fn drain(held: &mut VecDeque<Held>, cause: FlushCause, now_ms: u64) -> Vec<u64> {
        let n = releasable_prefix(held, cause, now_ms);
        (0..n).map(|_| held.pop_front().unwrap().m.timestamp).collect()
    }

    #[test]
    fn flush_releases_the_prefix_only() {
        // A head still waiting blocks the tail behind it, even when
        // the tail's own release condition is met: strictly FIFO so
        // per-thread order can never invert.
        let mut q = VecDeque::from([held_msg(1, 1, 10, 5_000), held_msg(2, 2, 20, 5_000)]);
        assert_eq!(drain(&mut q, FlushCause::Resolved(Uuid::from_u128(2)), 100), Vec::<u64>::new());
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn flush_releases_on_contact_resolved_for_that_aci() {
        let mut q =
            VecDeque::from([held_msg(1, 1, 10, 5_000), held_msg(1, 1, 20, 5_500), held_msg(2, 2, 30, 6_000)]);
        assert_eq!(drain(&mut q, FlushCause::Resolved(Uuid::from_u128(1)), 100), vec![10, 20]);
        assert_eq!(q.len(), 1, "the unresolved aci keeps waiting");
    }

    #[test]
    fn flush_releases_on_deadline() {
        // The hold-timeout path: a message whose fetch never resolved
        // posts at its deadline with the best label available; it is
        // never dropped.
        let mut q = VecDeque::from([held_msg(1, 1, 10, 1_000), held_msg(2, 2, 20, 2_000)]);
        assert_eq!(drain(&mut q, FlushCause::Deadline, 1_000), vec![10], "deadline is inclusive");
        assert_eq!(drain(&mut q, FlushCause::Deadline, 2_500), vec![20]);
        assert!(q.is_empty(), "a timed-out message is delivered, never dropped");
    }

    #[test]
    fn flush_all_releases_everything_in_arrival_order() {
        for cause in [FlushCause::Compose, FlushCause::Capacity, FlushCause::Terminal] {
            let mut q = VecDeque::from([
                held_msg(1, 1, 10, 5_000),
                held_msg(2, 2, 20, 6_000),
                held_msg(3, 1, 30, 7_000),
            ]);
            assert_eq!(drain(&mut q, cause, 0), vec![10, 20, 30], "cause {cause:?}");
            assert!(q.is_empty());
        }
    }

    #[test]
    fn navigation_keypress_never_flushes_holds() {
        // ISSUES r6 row 19: F1-F4, the arrows and Focus must not
        // release a held row on their own; that was the bug (the
        // Enter that leaves the boot screen released a hold 145 ms
        // after arrival, painting the raw uuid). The deadline and
        // resolved paths (flush_releases_on_deadline,
        // flush_releases_on_contact_resolved_for_that_aci) still do.
        for event in [
            ChatEvent::Focus,
            ChatEvent::F1,
            ChatEvent::F2,
            ChatEvent::F3,
            ChatEvent::F4,
            ChatEvent::Up,
            ChatEvent::Down,
            ChatEvent::Left,
            ChatEvent::Right,
            ChatEvent::Top,
            ChatEvent::Bottom,
        ] {
            assert_eq!(
                flush_cause_for_event(Some(event)),
                None,
                "a raw key event must never trigger a hold flush on its own"
            );
        }
        assert_eq!(flush_cause_for_event(None), None);
    }

    #[test]
    fn flush_is_idempotent() {
        let mut q = VecDeque::from([held_msg(1, 1, 10, 1_000)]);
        assert_eq!(drain(&mut q, FlushCause::Deadline, 1_500), vec![10]);
        assert_eq!(
            drain(&mut q, FlushCause::Deadline, 1_500),
            Vec::<u64>::new(),
            "a second flush delivers nothing twice"
        );
    }

    #[test]
    fn hard_cap_flushes_everything_in_order_then_delivers() {
        // Rule 1 admits past HOLD_CAPACITY for an already-held thread,
        // which is the only way the queue reaches the hard cap; at the
        // cap the whole queue flushes unconditionally, in order, and
        // the new message then delivers normally.
        let mut q: VecDeque<Held> =
            (0..HOLD_HARD_CAP as u64).map(|i| held_msg(1, 1, i, 5_000 + i)).collect();
        assert!(hold_decision(false, "Alice", false, false, true, q.len()));
        let drained = drain(&mut q, FlushCause::Capacity, 0);
        assert_eq!(drained, (0..HOLD_HARD_CAP as u64).collect::<Vec<_>>());
        assert!(q.is_empty());
    }

    #[test]
    fn a_held_message_is_never_dropped() {
        // Property style: feed 12 messages across 3 threads through
        // the queue and flush in a few different orders; the delivered
        // multiset must equal the input and per-thread order must be
        // preserved in every scenario.
        let mk = |i: u64| held_msg((i % 3) as u128, (i % 3) as u128, i, 1_000 + i * 10);
        for scenario in 0..3 {
            let mut q: VecDeque<Held> = (0..12).map(mk).collect();
            let mut delivered: Vec<u64> = Vec::new();
            match scenario {
                0 => {
                    delivered.extend(drain(&mut q, FlushCause::Resolved(Uuid::from_u128(0)), 0));
                    delivered.extend(drain(&mut q, FlushCause::Deadline, 1_060));
                    delivered.extend(drain(&mut q, FlushCause::Compose, 0));
                }
                1 => {
                    delivered.extend(drain(&mut q, FlushCause::Deadline, 2_000));
                    delivered.extend(drain(&mut q, FlushCause::Terminal, 0));
                }
                _ => {
                    delivered.extend(drain(&mut q, FlushCause::Capacity, 0));
                }
            }
            assert!(q.is_empty(), "scenario {scenario}: nothing left behind");
            let mut sorted = delivered.clone();
            sorted.sort_unstable();
            assert_eq!(
                sorted,
                (0..12).collect::<Vec<u64>>(),
                "scenario {scenario}: delivered multiset equals the input"
            );
            for t in 0..3u64 {
                let per: Vec<u64> = delivered.iter().copied().filter(|i| i % 3 == t).collect();
                let mut per_sorted = per.clone();
                per_sorted.sort_unstable();
                assert_eq!(per, per_sorted, "scenario {scenario}: thread {t} order preserved");
            }
        }
    }

    #[test]
    fn author_display_passes_a_named_label_through() {
        assert_eq!(author_display(&incoming_msg("Alice", "x"), &test_store()), "Alice");
    }

    #[test]
    fn author_display_shortens_a_dashed_uuid_label() {
        let m = incoming_msg("caa0817c-396f-4f56-bb38-837eb29446a4", "x");
        assert_eq!(author_display(&m, &test_store()), "uuid:caa0817c");
    }

    #[test]
    fn author_display_username_hint_fills_a_uuid_shaped_label() {
        let m = incoming_msg("caa0817c-396f-4f56-bb38-837eb29446a4", "x");
        let mut store = test_store();
        store.set_peer_username(m.uuid, "swordfish99");
        assert_eq!(author_display(&m, &store), "swordfish99");
    }

    #[test]
    fn author_display_hint_does_not_override_a_real_name() {
        let m = incoming_msg("Alice", "x");
        let mut store = test_store();
        store.set_peer_username(m.uuid, "swordfish99");
        assert_eq!(author_display(&m, &store), "Alice");
    }

    #[test]
    fn author_display_caps_the_label_at_24_chars() {
        let long = "a".repeat(40);
        let out = author_display(&incoming_msg(&long, "x"), &test_store());
        assert_eq!(out.chars().count(), 24);
        assert!(out.ends_with('\u{2026}'));
    }

    #[test]
    fn author_display_flattens_embedded_whitespace() {
        let out = author_display(&incoming_msg("Alice\nB.\tCarter", "x"), &test_store());
        assert_eq!(out, "Alice B. Carter");
    }

    #[test]
    fn author_display_group_fallback_uses_the_authors_uuid_not_the_threads() {
        // A group message files under a pseudo-thread uuid; the
        // fallback must derive from the author's raw label so two
        // group members never share one label.
        let mut m = incoming_msg("fcfd84ca-5beb-4897-b756-ee695c1cac9f", "x");
        m.group = true;
        m.uuid = Uuid::new_v5(&Uuid::NAMESPACE_OID, b"group-master-key");
        let out = author_display(&m, &test_store());
        assert_eq!(out, "uuid:fcfd84ca");
        let thread_short: String = m.uuid.simple().to_string().chars().take(8).collect();
        assert_ne!(out, format!("uuid:{}", thread_short));
    }

    #[test]
    fn overview_line2_outgoing_delivered_exact_layout() {
        // 2 indent + 10 label + 21 snippet + 5 badge = 38, the
        // measured budget (ignore/notes-r4-marks.md section 5.2).
        let d = summary(true, SendStatus::Delivered, "Ping heard, pong", 0);
        let line2 = overview_line2(&d);
        assert_eq!(
            line2,
            format!(
                "  delivered\u{a0}Ping heard, pong{}{}",
                "\u{a0}".repeat(5),
                "\u{a0}".repeat(5)
            )
        );
        assert_eq!(line2.chars().count(), 38);
    }

    #[test]
    fn overview_line2_label_field_words_per_state() {
        let cases = [
            (SendStatus::Pending, "sending\u{a0}\u{a0}\u{a0}"),
            (SendStatus::Sent, "sent\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}"),
            (SendStatus::Delivered, "delivered\u{a0}"),
            (SendStatus::Failed, "NOT SENT\u{a0}\u{a0}"),
        ];
        for (status, field) in cases {
            let line2 = overview_line2(&summary(true, status, "x", 0));
            let got: String = line2.chars().skip(2).take(10).collect();
            assert_eq!(got, field);
            assert_eq!(line2.chars().count(), 38);
        }
    }

    #[test]
    fn overview_line2_incoming_gets_ten_nbsp_and_the_badge() {
        let d = summary(false, SendStatus::Sent, "Pong heard. send and receive work.", 1);
        let line2 = overview_line2(&d);
        let label_field: String = line2.chars().skip(2).take(10).collect();
        assert_eq!(label_field, "\u{a0}".repeat(10));
        assert!(line2.ends_with("\u{a0}\u{a0}(1)"), "badge right-aligned in 5: {line2:?}");
        assert_eq!(line2.chars().count(), 38);
    }

    #[test]
    fn overview_line2_outgoing_snippet_has_no_chevron_prefix() {
        // The "> " prefix was the third tick of the "vvv" misreading;
        // its removal is what closes ISSUES r4 row 5.
        let d = summary(true, SendStatus::Delivered, "Ping heard, pong", 0);
        let line2 = overview_line2(&d);
        assert!(!line2.contains('>'), "chevron prefix survives: {line2:?}");
        assert!(!line2.contains("vv"), "old glyph survives: {line2:?}");
    }

    #[test]
    fn overview_row_lines_are_38_columns_nbsp_fused() {
        let d = summary(true, SendStatus::Delivered, "Ping heard, pong", 0);
        let row = overview_row(&d, 60_000);
        let lines: Vec<&str> = row.split('\n').collect();
        assert_eq!(lines.len(), 2);
        for l in &lines {
            assert_eq!(l.chars().count(), 38);
            assert!(!l.contains(' '), "ordinary spaces collapse in the typesetter: {l:?}");
        }
    }

    // Status-line base text (ISSUES r4 row 10): the app title plus
    // link state, replacing both libs/chat's "Use <- to raise menu"
    // i18n default and the old phone-number identity line. The three
    // strings below are the complete state set; render() adds the
    // peer label lead (Thread), last_status and the unread suffix.

    #[test]
    fn status_base_linked_is_the_bare_app_title() {
        assert_eq!(status_base_text(true, false, true), "sigchat");
    }

    #[test]
    fn status_base_unlinked_after_a_negative_lookup() {
        assert_eq!(status_base_text(false, false, false), "sigchat (unlinked)");
    }

    #[test]
    fn status_base_linking_while_pending_or_fields_not_loaded() {
        // A lookup in flight, and linked-but-fields-not-arrived (the
        // old "(loading linked account...)"), both read as linking.
        assert_eq!(status_base_text(false, true, false), "sigchat (linking...)");
        assert_eq!(status_base_text(true, false, false), "sigchat (linking...)");
    }

    #[test]
    fn status_base_linked_wins_over_a_lookup_still_in_flight() {
        // The hosted run's stuck header: a Focus probe sent during
        // the link ceremony is dropped by the worker, so its pending
        // flag never clears. The account arrived with LinkComplete,
        // so the header reads linked.
        assert_eq!(status_base_text(true, true, true), "sigchat");
    }

    // compose_status_text (ISSUES r4 row 13, reshaped by r9 rows
    // 37-39): the render-time composition of base + screen label +
    // hint + unread. "sigchat" always leads (the base already starts
    // with it, link-state parenthetical and all); an empty
    // `last_status` is the state the screen is in right after a
    // one-shot hint has self-cleared (see `render` /
    // `last_status_one_shot`), so it is pinned explicitly here as
    // "reads exactly like the base plus screen label, no leftover
    // separator or hint".

    #[test]
    fn compose_status_text_home_conversation_list_no_unread() {
        // The maintainer's exact words (ISSUES r9 row 38): "sigchat:
        // conversation list" with no unread suffix when there is
        // nothing unread.
        assert_eq!(compose_status_text("sigchat", None, None, "", 0), "sigchat: conversation list");
    }

    #[test]
    fn compose_status_text_home_conversation_list_with_unread_suffix() {
        // The maintainer's exact words: "sigchat: conversation list
        // (N unread)", parentheses and all, only when N > 0.
        assert_eq!(compose_status_text("sigchat", None, None, "", 5), "sigchat: conversation list (5 unread)");
    }

    #[test]
    fn compose_status_text_empty_hint_is_indistinguishable_from_no_hint() {
        // The exact post-self-clear state: last_status.clear() leaves
        // "", which must compose identically to never having set a
        // hint at all, or a cleared hint would still leave a trace
        // (an orphan "  " separator) in the painted status line.
        let with_no_hint = compose_status_text("sigchat", None, None, "", 0);
        let with_empty_hint = compose_status_text("sigchat", None, None, "", 0);
        assert_eq!(with_no_hint, with_empty_hint);
        assert_eq!(with_no_hint, "sigchat: conversation list");
    }

    #[test]
    fn compose_status_text_hint_appends_after_the_screen_label() {
        assert_eq!(
            compose_status_text("sigchat", None, None, "looking up username ...", 0),
            "sigchat: conversation list  looking up username ...",
        );
    }

    #[test]
    fn compose_status_text_thread_names_the_peer_identity_when_known() {
        // The maintainer's format (ISSUES r11 row 45): username when
        // known, number when known, both joined by a slash, and the
        // parentheses omitted entirely when neither is.
        assert_eq!(
            compose_status_text("sigchat", Some("Alice"), Some("alice.478"), "", 0),
            "sigchat: conversation with Alice (alice.478)"
        );
        assert_eq!(
            compose_status_text("sigchat", Some("Alice"), Some("+15555550100"), "", 0),
            "sigchat: conversation with Alice (+15555550100)"
        );
        assert_eq!(
            compose_status_text("sigchat", Some("Alice"), Some("alice.478/+15555550100"), "", 0),
            "sigchat: conversation with Alice (alice.478/+15555550100)"
        );
        assert_eq!(
            compose_status_text("sigchat", Some("Alice"), None, "", 0),
            "sigchat: conversation with Alice",
            "neither known, so no empty parentheses"
        );
    }

    fn compose_status_text_thread_says_conversation_with_the_peer() {
        // The maintainer's exact words (ISSUES r9 row 39): "sigchat:
        // chat with Alice", and "sigchat" still leads, not the peer
        // (r9 row 37: the peer used to lead ahead of it).
        assert_eq!(compose_status_text("sigchat", Some("Alice"), None, "", 0), "sigchat: conversation with Alice");
    }

    #[test]
    fn compose_status_text_thread_hint_trails_the_peer_label() {
        assert_eq!(
            compose_status_text("sigchat", Some("Alice"), None, "delivered = their device has it (final)", 0),
            "sigchat: conversation with Alice  delivered = their device has it (final)",
        );
    }

    #[test]
    fn compose_status_text_thread_unread_suffix_trails_everything_else() {
        assert_eq!(
            compose_status_text("sigchat", Some("Alice"), None, "looking up username ...", 3),
            "sigchat: conversation with Alice  looking up username ... (3 unread)",
        );
    }

    #[test]
    fn compose_status_text_carries_the_link_state_parenthetical_after_sigchat() {
        // The linked-state markers (unlinked, linking...) still show,
        // always right after the leading "sigchat" (r9 row 37).
        assert_eq!(
            compose_status_text("sigchat (unlinked)", None, None, "", 0),
            "sigchat (unlinked): conversation list",
        );
        assert_eq!(
            compose_status_text("sigchat (linking...)", Some("Alice"), None, "", 0),
            "sigchat (linking...): conversation with Alice",
        );
    }

    #[test]
    fn compose_status_text_always_starts_with_sigchat() {
        // ISSUES r9 row 37, checked directly against every base state
        // and every peer/hint/unread combination compose_status_text
        // can be called with.
        for base in [
            status_base_text(true, false, true),
            status_base_text(false, false, false),
            status_base_text(false, true, false),
        ] {
            for peer in [None, Some("Alice")] {
                for hint in ["", "looking up username ..."] {
                    for unread in [0, 1, 7] {
                        let status = compose_status_text(base, peer, None, hint, unread);
                        assert!(
                            status.starts_with("sigchat"),
                            "status {status:?} (base={base:?} peer={peer:?} hint={hint:?} unread={unread}) does not start with sigchat"
                        );
                    }
                }
            }
        }
    }

    // overview_step / overview_resolve: overview_sel is a plain
    // 0-based index into overview_uuids (the R3 header post and its
    // +1 offset are gone; the app title lives in the status line
    // now). These tests pin the clamp-and-resolve behavior against
    // libs/chat's own post_select so Up/Down never lands one row off
    // from the chat server's selection border and Enter opens
    // exactly the highlighted conversation.

    #[test]
    fn overview_step_from_none_lands_on_newest_either_direction() {
        // last == 2: three conversations at indices 0..=2.
        assert_eq!(overview_step(None, -1, 2), 2);
        assert_eq!(overview_step(None, 1, 2), 2);
    }

    #[test]
    fn overview_step_walks_up_to_the_oldest_and_stops() {
        let mut sel = Some(2);
        for expect in [1, 0, 0, 0] {
            sel = Some(overview_step(sel, -1, 2));
            assert_eq!(sel, Some(expect));
        }
    }

    #[test]
    fn overview_step_walks_down_from_the_oldest_and_stops_at_newest() {
        let mut sel = Some(0);
        for expect in [1, 2, 2, 2] {
            sel = Some(overview_step(sel, 1, 2));
            assert_eq!(sel, Some(expect));
        }
    }

    #[test]
    fn overview_resolve_index_zero_is_the_oldest_conversation() {
        // 0 is a real, openable thread now; the header's
        // never-a-thread special case left with the header.
        let uuids = vec![Uuid::from_u128(1), Uuid::from_u128(2)];
        assert_eq!(overview_resolve(&uuids, 0), Some(uuids[0]));
    }

    #[test]
    fn overview_resolve_out_of_range_index_is_never_a_thread() {
        let uuids = vec![Uuid::from_u128(1), Uuid::from_u128(2)];
        assert_eq!(overview_resolve(&uuids, 2), None);
    }

    #[test]
    fn overview_mapping_is_zero_based_end_to_end() {
        // Three conversations, oldest to newest, exactly as
        // show_overview pushes them into overview_uuids.
        let uuids = vec![Uuid::from_u128(10), Uuid::from_u128(20), Uuid::from_u128(30)];
        let last = uuids.len() - 1;

        // From no selection, Down (or Up) lands on the newest row,
        // matching where the real chat server's cursor lands too.
        let sel = overview_step(None, 1, last);
        assert_eq!(overview_resolve(&uuids, sel), Some(uuids[2]));

        // Walking Up steps back through mid to oldest, then stays
        // pinned on the oldest no matter how many extra Ups arrive,
        // exactly as post_select pins the real cursor at index 0.
        let sel = overview_step(Some(sel), -1, last);
        assert_eq!(overview_resolve(&uuids, sel), Some(uuids[1]));
        let sel = overview_step(Some(sel), -1, last);
        assert_eq!(overview_resolve(&uuids, sel), Some(uuids[0]));
        let sel = overview_step(Some(sel), -1, last);
        assert_eq!(overview_resolve(&uuids, sel), Some(uuids[0])); // pinned at the oldest

        // Down from the oldest walks onto the middle row, not
        // skipping a row or jumping to the newest.
        let sel = overview_step(Some(sel), 1, last);
        assert_eq!(overview_resolve(&uuids, sel), Some(uuids[1]));
    }

    // Boot-log line formats (ISSUES r4 rows 1-4). Every dot-leader
    // line is exactly BOOT_RULE_COLS wide; the exact strings are
    // pinned so a drive-by label change shows up as a test diff, not
    // as a surprise on the device.

    #[test]
    fn boot_pddb_line_mounted_shows_the_basis_name() {
        // Row 1: label "pddb", the basis name in the value slot is
        // the mount proof.
        let line = boot_pddb_line(true, ".System");
        assert_eq!(line, "> pddb ................. .System");
        assert_eq!(line.chars().count(), BOOT_RULE_COLS);
    }

    #[test]
    fn boot_pddb_line_unmounted_says_not_mounted() {
        let line = boot_pddb_line(false, ".System");
        assert_eq!(line, "> pddb ............. not mounted");
        assert_eq!(line.chars().count(), BOOT_RULE_COLS);
    }

    #[test]
    fn boot_device_line_label_is_device_name() {
        // Row 4: the label is "device name", not "device".
        let line = boot_line("device name", "xous");
        assert_eq!(line, "> device name ............. xous");
        assert_eq!(line.chars().count(), BOOT_RULE_COLS);
    }

    #[test]
    fn boot_account_line_unlinked_is_parenthesized() {
        // Row 3: the unlinked boot prints "(not linked)" in the
        // value slot.
        let line = boot_line("account", "(not linked)");
        assert_eq!(line, "> account ......... (not linked)");
        assert_eq!(line.chars().count(), BOOT_RULE_COLS);
    }

    #[test]
    fn boot_account_line_linked_shows_the_number() {
        let line = boot_line("account", "+15555550100");
        assert_eq!(line, "> account ......... +15555550100");
        assert_eq!(line.chars().count(), BOOT_RULE_COLS);
    }

    /// Lines a notify modal will actually paint for `text`: it wraps
    /// on its own AND honours hard newlines, so the rendered height is
    /// the sum, not the larger of the two. Wrapping is estimated at a
    /// deliberately narrow 30 columns, because the modal font is
    /// proportional and a pessimistic guess is the safe direction.
    fn estimated_modal_lines(text: &str) -> usize {
        text.lines()
            .map(|line| {
                let mut rows = 1;
                let mut col = 0;
                for word in line.split_whitespace() {
                    let w = word.chars().count();
                    if col == 0 {
                        col = w;
                    } else if col + 1 + w <= 30 {
                        col += 1 + w;
                    } else {
                        rows += 1;
                        col = w;
                    }
                }
                rows
            })
            .sum()
    }

    /// Every modal string this app shows must fit its modal.
    ///
    /// This exists because unit tests kept passing while the screen
    /// clipped. Two texts were caught on camera mid-sentence in one
    /// round: SERVER_ADDRESS_TEXT (r8, 19 hard newlines) and the keys
    /// help after r7 widened it. Per-line width was the wrong measure;
    /// total rendered height is the real constraint.
    ///
    /// The budget is calibrated from observation, and the numbers are
    /// measured rather than guessed: both strings that were seen
    /// clipping on camera estimate at 27 rows by this function, while
    /// the strings that render fully sit at 15 (SERVER_ADDRESS_TEXT,
    /// rewritten), 12 (HELP_TIME_AND_MARKS), 9 (SWITCH_ACCOUNT_TEXT
    /// and WIPE_CONFIRM_QUERY), 7 and 2. 17 sits above every string
    /// known to fit and well below both known to clip.
    const MODAL_LINE_BUDGET: usize = 17;

    #[test]
    fn every_modal_string_fits_its_modal() {
        for (name, text) in [
            ("SERVER_ADDRESS_TEXT", SERVER_ADDRESS_TEXT),
            ("SWITCH_ACCOUNT_TEXT", SWITCH_ACCOUNT_TEXT),
            ("STRANGER_DANGER_TEXT", STRANGER_DANGER_TEXT),
            ("HELP_TIME_AND_MARKS", HELP_TIME_AND_MARKS),
            ("MSGREQ_INSTRUCTION_BAR", MSGREQ_INSTRUCTION_BAR),
            ("WIPE_CONFIRM_QUERY", WIPE_CONFIRM_QUERY),
        ] {
            let rows = estimated_modal_lines(text);
            assert!(
                rows <= MODAL_LINE_BUDGET,
                "{} needs about {} rows, over the {} row budget: shorten it or split it across two modals rather than letting it clip",
                name,
                rows,
                MODAL_LINE_BUDGET
            );
        }
    }

    #[test]
    fn boot_subline_hangs_under_its_parent_and_keeps_the_column_rule() {
        // The one promise the boot log makes is that every value ends
        // in the same column. The child row keeps it, and is marked a
        // child by a deeper indent than the "> " marker above it (r9
        // row 35: a 2-space indent put "address" directly under
        // "signal" and did not read as a child).
        let parent = boot_line("signal status", "connected");
        let child = boot_subline("address", SIGNAL_SERVICE_HOST);
        assert_eq!(parent, "> signal status ...... connected");
        assert_eq!(child, "    address .... chat.signal.org");
        assert_eq!(parent.chars().count(), BOOT_RULE_COLS);
        assert_eq!(child.chars().count(), BOOT_RULE_COLS, "values end in the same column");
        assert!(child.starts_with("    ") && !child.starts_with("> "), "child carries no marker");
    }

    #[test]
    fn boot_address_line_matches_the_configured_service_host() {
        // SIGNAL_SERVICE_HOST is a display copy of the host in
        // SignalServers::Production's service_url, which the library
        // keeps private. If the connection path stops being
        // Production, this pairing has to move with it.
        assert_eq!(SIGNAL_SERVICE_HOST, "chat.signal.org");
        assert!(!SIGNAL_SERVICE_HOST.contains("://"), "host only, the scheme would break the rule");
    }

    #[test]
    fn server_address_text_says_planned_not_available_and_names_the_reset() {
        assert!(SERVER_ADDRESS_TEXT.contains("Not implemented yet"));
        assert!(SERVER_ADDRESS_TEXT.contains("flatline"));
        assert!(SERVER_ADDRESS_TEXT.contains("certificate"));
        assert!(SERVER_ADDRESS_TEXT.contains("factory reset"));
        assert!(SERVER_ADDRESS_TEXT.contains("delinked"));
        // The notify modal WRAPS and sizes itself to the content,
        // so per-line width is not the constraint: hard newlines are.
        // The first cut of this string carried 19 of them and the
        // modal clipped its last sentence on camera (r7 recording,
        // beat-r5-11). Budgets calibrated against SWITCH_ACCOUNT_TEXT,
        // which renders in 5 wrapped lines and fits comfortably.
        assert!(
            SERVER_ADDRESS_TEXT.lines().count() <= 4,
            "let the modal wrap; hard breaks are what overflowed it"
        );
        assert!(
            SERVER_ADDRESS_TEXT.chars().count() <= 420,
            "too long for one modal, split it rather than clipping"
        );
    }

    #[test]
    fn account_menu_second_entry_is_the_server_address() {
        let labels = account_menu_labels();
        assert_eq!(labels[2], "Server address", "the Some(2) arm shows SERVER_ADDRESS_TEXT");
    }

    #[test]
    fn boot_line_keeps_a_minimum_dot_leader_when_over_budget() {
        // Long label plus long value cannot fit in BOOT_RULE_COLS;
        // the leader clamps at two dots instead of vanishing.
        let line = boot_line("account", "+491234567890123456789");
        assert_eq!(line, "> account .. +491234567890123456789");
    }

    // should_mark_read_on_deliver (ISSUES r9 row 40): the pure guard
    // behind deliver_message's live-append fix. A message that lands
    // in the thread currently open on screen must be marked read
    // right away, or it inflates total_unread() forever (the
    // maintainer's "why does it say 1 unread" question; store.rs's
    // `live_append_to_the_open_thread_stays_read` and
    // `without_the_live_append_read_call_a_second_message_stays_unread`
    // pin the resulting store behaviour). A pending message-request
    // view must never be marked read this way, since its messages are
    // deliberately kept out of MessageStore.

    #[test]
    fn should_mark_read_when_its_thread_is_the_one_open() {
        let uuid = Uuid::from_u128(0xa11ce);
        assert!(should_mark_read_on_deliver(&Screen::Thread { uuid }, uuid, false));
    }

    #[test]
    fn should_not_mark_read_when_a_different_thread_is_open() {
        let open = Uuid::from_u128(0xa11ce);
        let delivered_to = Uuid::from_u128(0xb0b);
        assert!(!should_mark_read_on_deliver(&Screen::Thread { uuid: open }, delivered_to, false));
    }

    #[test]
    fn should_not_mark_read_when_the_open_thread_is_a_pending_request() {
        // A request is deliberately not in MessageStore; marking it
        // read here would be meaningless at best and a sign the
        // pending buffer and the store got confused at worst.
        let uuid = Uuid::from_u128(0xb0b);
        assert!(!should_mark_read_on_deliver(&Screen::Thread { uuid }, uuid, true));
    }

    #[test]
    fn should_not_mark_read_off_a_thread_screen() {
        let uuid = Uuid::from_u128(0xa11ce);
        for screen in [Screen::Home, Screen::Menu, Screen::Boot, Screen::Settings] {
            assert!(!should_mark_read_on_deliver(&screen, uuid, false), "{screen:?} is not a thread");
        }
    }

    // ---- message requests (ISSUES r5 row 16) ----

    /// Pixel advance of `s` in GlyphStyle::Regular, the style
    /// open_pending_thread posts with; mirror of `bold_px`.
    fn regular_px(s: &str) -> usize {
        s.chars()
            .map(|c| {
                let g = blitstr2::style_glyph(locales::LANG, c, &blitstr2::GlyphStyle::Regular);
                g.wide as usize + g.kern as usize
            })
            .sum()
    }

    #[test]
    fn instruction_bar_lines_fit_the_bubble_budget() {
        // The bar posts as a Regular bubble; every line must fit the
        // 260 px bubble text column (HEADER_PX_BUDGET) so nothing
        // wraps mid-instruction and the RIGHT/DOWN/UP line stays one
        // line.
        for line in MSGREQ_INSTRUCTION_BAR.split('\n') {
            assert!(
                regular_px(line) <= HEADER_PX_BUDGET,
                "instruction-bar line overflows the {} px budget at {} px: {:?}",
                HEADER_PX_BUDGET,
                regular_px(line),
                line
            );
        }
    }

    #[test]
    fn instruction_bar_exact_wording() {
        // The plan section 3 copy, fitted; pinned so drift is a test
        // diff. The profile line is correct copy per
        // ignore/notes-msgreq-protocol.md Q7 (presage attaches the
        // profile key to every 1:1 send).
        assert_eq!(
            MSGREQ_INSTRUCTION_BAR,
            "New contact. Not yet in your contacts.\nRIGHT: accept  DOWN: delete  UP: info\nAccepting shares your name and profile\nphoto with this sender."
        );
        assert_eq!(MSGREQ_BAR_TS, u64::MAX, "the bar must sort after every real message");
    }

    fn pending_req(bodies: &[(&str, u64)]) -> crate::msgreq::PendingRequest {
        crate::msgreq::PendingRequest {
            msgs: bodies
                .iter()
                .map(|(b, ts)| PendingMsg {
                    author_label: "caa0817c-396f-4f56-bb38-837eb29446a4".into(),
                    body: b.to_string(),
                    timestamp: *ts,
                    group: false,
                })
                .collect(),
            first_contact_ms: bodies.first().map(|(_, ts)| *ts).unwrap_or(0),
            phone: None,
            total_seen: bodies.len() as u32,
        }
    }

    #[test]
    fn request_overview_row_shape() {
        // Plan 4.3: two 38-column nbsp-fused lines, '?' flag,
        // "request" in the label field, the FIRST buffered message
        // as the snippet, the count as the badge.
        let p = pending_req(&[("hey, meet at 6", 60_000), ("hello?", 120_000)]);
        let row = request_overview_row("uuid:caa0817c", &p, 180_000);
        let lines: Vec<&str> = row.split('\n').collect();
        assert_eq!(lines.len(), 2);
        for l in &lines {
            assert_eq!(l.chars().count(), 38, "line {l:?}");
            assert!(!l.contains(' '), "nbsp-fused: {l:?}");
        }
        assert!(lines[0].starts_with("?uuid:caa0817c"), "'?' flag, not '*': {:?}", lines[0]);
        assert!(lines[0].ends_with("1m"), "recency from the LAST message: {:?}", lines[0]);
        let label_field: String = lines[1].chars().skip(2).take(10).collect();
        assert_eq!(label_field, "request\u{a0}\u{a0}\u{a0}");
        assert!(lines[1].contains("hey,\u{a0}meet\u{a0}at\u{a0}6"), "first message is the snippet");
        assert!(lines[1].ends_with("\u{a0}\u{a0}(2)"), "badge right-aligned in 5: {:?}", lines[1]);
    }

    #[test]
    fn request_overview_row_cannot_be_mistaken_for_unread() {
        let p = pending_req(&[("hi", 1_000)]);
        let row = request_overview_row("Mallory", &p, 2_000);
        assert!(!row.starts_with('*'), "request flag must differ from the unread flag");
        assert!(row.starts_with('?'));
    }

    #[test]
    fn request_display_name_prefers_resolved_label_then_hint_then_short_uuid() {
        let uuid = Uuid::from_u128(0xcaa0_817c);
        let store = test_store();
        // Raw-uuid author label, no hint: short uuid.
        let p = pending_req(&[("x", 1)]);
        assert_eq!(request_display_name(&store, uuid, &p), "uuid:caa0817c");
        // Username hint fills a raw-uuid label.
        let mut store = test_store();
        store.set_peer_username(uuid, "swordfish99");
        assert_eq!(request_display_name(&store, uuid, &p), "swordfish99");
        // A resolved label outranks the hint.
        let mut named = pending_req(&[("x", 1)]);
        named.msgs[0].author_label = "Mallory".into();
        assert_eq!(request_display_name(&store, uuid, &named), "Mallory");
        // A recorded thread title (group name) outranks everything.
        store.set_thread_title(uuid, "Party Planning");
        assert_eq!(request_display_name(&store, uuid, &named), "Party Planning");
    }

    #[test]
    fn msgreq_info_text_exact_format() {
        // The UP info modal (plan 4.4): what sigchat can actually
        // surface today, pinned.
        assert_eq!(
            msgreq_info_text(
                "caa0817c-396f-4f56-bb38-837eb29446a4",
                Some("+15550001111"),
                Some("swordfish99"),
                3,
                "08-13 14:32",
            ),
            "Message request\n\nuuid/aci: caa0817c-396f-4f56-bb38-837eb29446a4\nphone: +15550001111\nusername: swordfish99\nmessages: 3\nfirst contact: 08-13 14:32"
        );
        assert_eq!(
            msgreq_info_text("caa0817c-396f-4f56-bb38-837eb29446a4", None, None, 1, "14:32"),
            "Message request\n\nuuid/aci: caa0817c-396f-4f56-bb38-837eb29446a4\nphone: (unknown)\nusername: (unknown)\nmessages: 1\nfirst contact: 14:32"
        );
    }

    #[test]
    fn delete_confirm_and_block_notice_wording() {
        assert_eq!(
            MSGREQ_DELETE_CONFIRM,
            "This message request will be\ndeleted either way.\n\nAlso block this sender?"
        );
        assert_eq!(
            MSGREQ_BLOCK_NOT_IMPLEMENTED,
            "Blocking is not implemented yet.\nThe request was deleted, but the\nsender is not blocked and can\nsend a new request later."
        );
    }

    #[test]
    fn account_menu_labels_match_the_match_arms_order() {
        // account_menu's Some(N) arms are hardcoded to this order;
        // this test is the guard against the two silently drifting
        // apart. ISSUES r7 row 26 dropped "Second account" (it used
        // to sit at index 3, renumbering everything after it), row 27
        // renamed "Change basis" to "Switch Account (Plausible
        // Deniability)", row 29 renamed "Wipe account" to "Wipe and
        // quit" and made it real. Six entries now, not seven.
        let labels = account_menu_labels();
        assert_eq!(
            labels,
            vec![
                "Profile info",
                "Link new account",
                "Server address",
                "Switch Account (Plausible Deniability)",
                "Stranger danger",
                "Wipe and quit",
            ]
        );
    }

    #[test]
    fn account_menu_labels_has_exactly_six_entries() {
        // Pins the count independently of the exact strings above, so
        // a future edit that drops or adds an entry without updating
        // the ordering test still fails loudly (the maintainer's own
        // stated hazard: dropping an entry renumbers every match arm
        // after it).
        assert_eq!(account_menu_labels().len(), 6);
    }

    #[test]
    fn switch_account_text_ends_in_todo() {
        // ISSUES r7 row 27: explains the basis switch is how Xous
        // PDDB gets plausible deniability, and that it is not
        // implemented yet.
        assert!(SWITCH_ACCOUNT_TEXT.contains("PDDB"));
        assert!(SWITCH_ACCOUNT_TEXT.contains("plausible deniability"));
        assert!(SWITCH_ACCOUNT_TEXT.ends_with("TODO."));
    }

    #[test]
    fn stranger_danger_text_is_exact() {
        // ISSUES r7 row 28: the maintainer specified this string
        // verbatim.
        assert_eq!(STRANGER_DANGER_TEXT, "This blocks all new account requests. TODO.");
    }

    #[test]
    fn help_time_and_marks_explains_utc_and_checkmarks() {
        // ISSUES r7 row 25: the two explanations the maintainer asked
        // for, both present.
        assert!(HELP_TIME_AND_MARKS.contains("UTC"));
        assert!(HELP_TIME_AND_MARKS.contains("17:20Z"));
        assert!(HELP_TIME_AND_MARKS.contains("TODO"), "local timezone is still owed");
        assert!(HELP_TIME_AND_MARKS.contains("Zulu"));
        assert!(HELP_TIME_AND_MARKS.contains("One check"));
        assert!(HELP_TIME_AND_MARKS.contains("Two checks"));
        assert!(HELP_TIME_AND_MARKS.contains("not sent"));
    }

    #[test]
    fn wipe_confirm_query_names_the_consequence() {
        // ISSUES r7 row 29: the user must know this is destructive
        // and permanent before the No/Yes list even shows.
        assert!(WIPE_CONFIRM_QUERY.contains("permanently deletes"));
        assert!(WIPE_CONFIRM_QUERY.contains("cannot be undone"));
    }

    #[test]
    fn is_sigchat_owned_dict_accepts_only_signal_and_sigchat_prefixes() {
        // ISSUES r7 row 29's own instruction: "delete ONLY dicts this
        // app owns. Never delete another app's data." Every real
        // sigchat dict name accepted; a deliberate near-miss
        // ("signals.", not "signal.") and two other apps' dicts
        // rejected.
        for owned in [
            "signal.state",
            "signal.contacts",
            "signal.threads.deadbeef",
            "signal.protocol.aci.session",
            "signal.request_state",
            "sigchat.dialogue",
            "sigchat.account",
        ] {
            assert!(is_sigchat_owned_dict(owned), "should own {owned:?}");
        }
        for foreign in ["vault.totp", "wifi.networks", "signals.other", ""] {
            assert!(!is_sigchat_owned_dict(foreign), "should not own {foreign:?}");
        }
    }

    #[test]
    fn wipe_sweep_targets_selects_only_threads_and_sigchat_dicts() {
        // The pure part of finish_wipe_and_quit's sweep step: given a
        // full store listing, pick out exactly the thread dicts plus
        // sigchat.dialogue/sigchat.account, and nothing Cmd::Logout
        // or RequestStore::wipe already own.
        let all: Vec<String> = [
            "signal.state",
            "signal.contacts",
            "signal.groups",
            "signal.protocol.aci.session",
            "signal.protocol.pni.sender_key",
            "signal.request_state",
            "signal.threads.aaaa",
            "signal.threads.bbbb",
            "sigchat.dialogue",
            "sigchat.account",
            "vault.totp",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let mut targets = wipe_sweep_targets(&all);
        targets.sort();
        assert_eq!(
            targets,
            vec!["sigchat.account", "sigchat.dialogue", "signal.threads.aaaa", "signal.threads.bbbb"]
        );
    }

    #[test]
    fn wipe_sweep_targets_excludes_dicts_the_cmd_logout_path_already_owns() {
        // Proves the second filter narrows past mere ownership:
        // signal.state and signal.request_state both have an owned
        // prefix but must NOT appear, because Cmd::Logout ->
        // Store::clear and RequestStore::wipe already delete them,
        // and listing them again here would only be able to drift
        // out of sync with those.
        let all: Vec<String> =
            ["signal.state", "signal.request_state"].iter().map(|s| s.to_string()).collect();
        assert!(wipe_sweep_targets(&all).is_empty());
    }

    #[test]
    fn wipe_sweep_targets_is_empty_for_an_empty_store() {
        assert!(wipe_sweep_targets(&[]).is_empty());
    }

    #[test]
    fn help_time_and_marks_fits_its_modal() {
        // Per-line width is NOT the constraint for a notify modal:
        // it wraps on its own, and hard newlines are what overflow it.
        // That lesson cost two clipped screens (r7). The real budget
        // is rendered height, enforced for every modal string at once
        // by every_modal_string_fits_its_modal, so this test now
        // guards the thing that actually breaks.
        assert!(
            estimated_modal_lines(HELP_TIME_AND_MARKS) <= MODAL_LINE_BUDGET,
            "help modal would clip: {} rows",
            estimated_modal_lines(HELP_TIME_AND_MARKS)
        );
    }
}
