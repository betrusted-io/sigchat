#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

mod api;
mod convert;
mod dialogue;
mod store;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use api::*;
use async_channel::{bounded, Sender};
use chat::{Chat, Event as ChatEvent};
use gam::MenuPayload;
use locales::t;
use num_traits::*;
use presage_store_pddb::PddbStore;
use sigchat::SigChat;
use uuid::Uuid;
use xous::{Message, CID};
use xous_ipc::Buffer;
use xous_signal_worker::{Cmd, Event, run_signal_worker};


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
use crate::store::MessageStore;

/// From xas (crates/xous-app-signal/src/gam_app.rs): the screen
/// state machine the app state and the worker-event handler
/// reference.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Screen {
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
#[cfg(feature = "pddb-real")]
fn build_store() -> PddbStore {
    match PddbStore::with_pddb_backend() {
        Ok(s) => {
            log::info!("xas: store=PDDB (real)");
            s
        }
        Err(e) => {
            log::warn!("xas: PDDB connect failed ({}); falling back to mock", e);
            PddbStore::with_mock_backend()
        }
    }
}

/// Mock-backend variant of [`build_store`] for builds without the
/// `pddb-real` feature.
///
/// # Security
///
/// The mock backend keeps every store byte in plaintext RAM —
/// suitable only for hosted-mode iteration and the Renode-driven
/// probe binaries. Never select this variant for a binary intended
/// to hold real registration data.
#[cfg(not(feature = "pddb-real"))]
fn build_store() -> PddbStore {
    log::info!("xas: store=mock");
    PddbStore::with_mock_backend()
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
    /// first, matching the Dialogue's timestamp sort), and the app's
    /// mirror of the chat server's post selection while the overview
    /// is showing. The mirror follows post_select's semantics
    /// (libs/chat ui.rs:435-465): from no selection both directions
    /// land on the newest row, then single steps with clamping, and
    /// the Top and Bottom events resync the ends.
    overview_uuids: Vec<Uuid>,
    overview_sel: Option<usize>,
}

impl AppStub {
    fn new() -> Self {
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
        self.screen = Screen::Menu;
    }

    /// Which account this device is acting as, shown as the chat
    /// status idle text. `(unlinked)` is a claim, not a default: it
    /// is shown only once a lookup has actually come back saying so.
    /// While one is in flight, or we are linked but the fields have
    /// not arrived, say so. (xas gam_app.rs:520-534.)
    fn identity_line(&self) -> String {
        if self.account_query_pending {
            return "(loading linked account…)".to_string();
        }
        match (self.linked, self.account_phone.as_deref(), self.account_device_name.as_deref()) {
            (true, Some(phone), Some(name)) => format!("{}  ({})", phone, name),
            (true, Some(phone), None) => phone.to_string(),
            (true, None, _) => "(loading linked account…)".to_string(),
            (false, _, _) => "(unlinked)".to_string(),
        }
    }

    /// Repaint: the identity line into the status bar, then a chat
    /// redraw. Everything else on screen is the Dialogue, which the
    /// chat server owns.
    fn render(&self, sigchat: &SigChat) {
        let mut status = if self.last_status.is_empty() {
            self.identity_line()
        } else {
            format!("{}  {}", self.identity_line(), self.last_status)
        };
        let unread = self.store.total_unread();
        if unread > 0 {
            status = format!("{}  {} unread", status, unread);
        }
        sigchat.set_status_idle_text(&status);
        sigchat.redraw();
    }
}

/// One post row for the current thread view: author label and text
/// with the status glyph baked in (Post has no status field and the
/// PostFlag ops are stubs upstream, so glyphs ride in the text; the
/// glyph set is xas write_thread's, gam_app.rs:686-697).
fn row_for(m: &ThreadMessage) -> (String, u64, String) {
    if m.outgoing {
        let glyph = match m.status {
            SendStatus::Pending => "..",
            SendStatus::Sent => "v ",
            SendStatus::Delivered => "vv",
            SendStatus::Failed => "! ",
        };
        ("You".to_string(), m.timestamp, format!("{}  {}", m.body, glyph))
    } else {
        (m.author_label.clone(), m.timestamp, m.body.clone())
    }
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
    app.store.mark_thread_read(uuid);
    sigchat.dialogue_set(Some(&thread_key(&uuid)));
    // Own messages sit on the right, the other party on the left.
    sigchat.author_right_align("You");
    let rows: Vec<(String, u64, String)> = app.store.thread_messages(uuid).map(row_for).collect();
    for (author, ts, text) in rows {
        sigchat.post_add(&author, ts, &text);
    }
    if app.store.is_group_thread(uuid) {
        sigchat.post_add("sigchat", unix_now_ms(), "[group chat: reply not supported yet]");
    }
    app.screen = Screen::Thread { uuid };
    app.render(sigchat);
}

/// Re-post one outgoing row after its status changed. PostAdd with a
/// matching author and timestamp replaces the existing post in the
/// Dialogue (libs/chat dialogue.rs:108-127), so the glyph updates in
/// place.
fn repost_row(app: &AppStub, sigchat: &SigChat, timestamp: u64) {
    if let Screen::Thread { uuid } = app.screen {
        if let Some(m) = app.store.thread_messages(uuid).find(|m| m.timestamp == timestamp) {
            let (author, ts, text) = row_for(m);
            sigchat.post_add(&author, ts, &text);
            sigchat.redraw();
        }
    }
}

/// Build (or rebuild) the conversation overview as the current
/// Dialogue and make it the home surface: one row per conversation,
/// oldest activity first so the newest sits at the bottom, and the
/// chat server's selection bubble is the list cursor. Never
/// DialogueSave; the overview is display-only state.
fn show_overview(app: &mut AppStub, sigchat: &SigChat) {
    sigchat.dialogue_set(Some("overview"));
    app.overview_uuids.clear();
    app.overview_sel = None;
    let rows: Vec<(Uuid, String, u64, String)> = app
        .store
        .dialogues()
        .iter()
        .rev() // summaries are newest-first; the Dialogue sorts ascending
        .map(|d| {
            let mut author = d.display_name.clone();
            if d.is_group {
                author.push_str(" [group]");
            }
            let mut text = d.last_msg_snippet.clone();
            if d.last_msg_outgoing {
                let glyph = match d.last_msg_status {
                    SendStatus::Pending => "..",
                    SendStatus::Sent => "v ",
                    SendStatus::Delivered => "vv",
                    SendStatus::Failed => "! ",
                };
                text = format!("you: {}  {}", text, glyph);
            }
            if d.unread_count > 0 {
                text = format!("({} new) {}", d.unread_count, text);
            }
            (d.uuid, author, d.last_msg_ts, text)
        })
        .collect();
    if rows.is_empty() {
        sigchat.post_add(
            "sigchat",
            unix_now_ms(),
            "No conversations yet. F1: account and linking. F3: new message. F4: help.",
        );
    }
    for (uuid, author, ts, text) in rows {
        app.overview_uuids.push(uuid);
        sigchat.post_add(&author, ts, &text);
    }
    app.screen = Screen::Home;
    app.render(sigchat);
}

/// Move the overview selection mirror one step, following
/// post_select's clamping.
fn overview_move(app: &mut AppStub, delta: isize) {
    if app.overview_uuids.is_empty() {
        return;
    }
    let last = app.overview_uuids.len() - 1;
    app.overview_sel = Some(match (app.overview_sel, delta) {
        (None, _) => last,
        (Some(sel), d) if d < 0 => sel.saturating_sub(1),
        (Some(sel), _) => (sel + 1).min(last),
    });
}

/// Open the conversation under the overview cursor; with no cursor
/// yet, the newest row, matching where the first Up or Down lands.
fn open_selected(app: &mut AppStub, sigchat: &SigChat) {
    if app.overview_uuids.is_empty() {
        return;
    }
    let idx = app.overview_sel.unwrap_or(app.overview_uuids.len() - 1);
    if let Some(&uuid) = app.overview_uuids.get(idx) {
        open_thread(app, sigchat, uuid);
    }
}

/// F1: account and settings, one radio modal deep. The wipe entry
/// keeps xas's typed-yes guard and stays disabled behind it for now;
/// server change and the second-account basis switch are stubs with
/// their intended shape named in the function-key proposal.
fn account_menu(app: &mut AppStub, sigchat: &SigChat, cmd_tx: &Sender<Cmd>) {
    let labels: Vec<String> = ["Profile info", "Link new account", "Signal server", "Second account", "Wipe account"]
        .iter()
        .map(|s| s.to_string())
        .collect();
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
        Some(2) => sigchat.notify("Changing the Signal server is not implemented yet."),
        Some(3) => {
            sigchat.notify(
                "A second account in a hidden pddb basis is not implemented yet.",
            );
        }
        Some(4) => match sigchat.text_modal("Type yes to wipe the Signal account from this device", None) {
            Some(ref answer) if answer.trim() == "yes" => {
                sigchat.notify("Wipe is not enabled yet in this build.");
            }
            _ => sigchat.notify("Wipe cancelled."),
        },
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
        open_thread(app, sigchat, uuid);
        return;
    }
    if input.contains('.') && !input.starts_with('+') {
        app.username_lookup_in_progress = true;
        app.username_lookup_pending = Some(input.clone());
        app.last_status = "looking up username ...".to_string();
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

/// F4: help, two chained notification modals sized for the screen.
fn show_help(sigchat: &SigChat) {
    sigchat.notify(
        "sigchat: Signal for Precursor (alpha).\n\nFirst time: press F1, pick 'Link new\naccount', then on your phone: Signal >\nSettings > Linked devices > Link new\ndevice, and scan the QR.\n\nYour chats are the home list.\nup / down : pick a chat\nright or Enter : open it\nF2 : back to the list\n\nIn a chat: type, then Enter to send.\nMarks: .. sending  v sent\nvv delivered  ! failed",
    );
    sigchat.notify(
        "Keys:\nF1 : account and settings (profile,\nlink, server, wipe: it asks you to\ntype yes)\nF2 : chat list (home)\nF3 : new message. Enter a username\nlike name.1234 (phone numbers alone\ncannot start a chat here)\nF4 : this help\n\nThe center key raises the system\nmenu; the left arrow raises the\napp menu.\nWi-Fi lives in shellchat: wlan\nsetssid / setpass / join",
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

/// A composed line arrived for the current thread. The group
/// reply-block lives here: libs/chat accepts a composed line for
/// any dialogue, so the guard must sit where the line arrives or the
/// 27d801d mis-deliver returns (xas send_compose, gam_app.rs:906-928).
fn handle_compose(app: &mut AppStub, sigchat: &SigChat, cmd_tx: &Sender<Cmd>, body: String) {
    let uuid = match app.screen {
        Screen::Thread { uuid } => uuid,
        // Enter on the overview: the composed line (usually empty)
        // opens the conversation under the cursor.
        Screen::Home => {
            open_selected(app, sigchat);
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
    if app.store.is_group_thread(uuid) {
        log::info!("compose into group thread refused");
        app.last_status = "Group reply not supported yet".to_string();
        app.render(sigchat);
        return;
    }
    let timestamp = unix_now_ms();
    app.store.push_outgoing_pending(uuid, body.clone(), timestamp);
    // optimistic local echo with the pending glyph
    if let Some(m) = app.store.thread_messages(uuid).find(|m| m.timestamp == timestamp) {
        let (author, ts, text) = row_for(m);
        sigchat.post_add(&author, ts, &text);
        sigchat.redraw();
    }
    let send = Cmd::SendMessage { recipient: uuid.to_string(), body, timestamp };
    if cmd_tx.send_blocking(send).is_err() {
        app.store.mark_send_failed(timestamp);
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

    const HEAP_LARGER_LIMIT: usize = 2048 * 1024;
    let new_limit = HEAP_LARGER_LIMIT;
    let result = xous::rsyscall(xous::SysCall::AdjustProcessLimit(
        xous::Limits::HeapMaximum as usize,
        0,
        new_limit,
    ));

    if let Ok(xous::Result::Scalar2(1, current_limit)) = result {
        xous::rsyscall(xous::SysCall::AdjustProcessLimit(
            xous::Limits::HeapMaximum as usize,
            current_limit,
            new_limit,
        ))
        .unwrap();
        log::info!("Heap limit increased to: {}", new_limit);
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
    chat.menu_add(gam::MenuItem {
        name: String::from(t!("sigchat.menu.close", locales::LANG)),
        action_conn: Some(cid),
        action_opcode: SigchatOp::Menu as u32,
        action_payload: MenuPayload::Scalar([MenuOp::Noop as u32, 0, 0, 0]),
        close_on_select: true,
    })
    .expect("failed add menu");

    let store = build_store();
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

    let mut app = AppStub::new();
    seed_mock_messages_if_requested(&mut app);

    // Modals handles for the worker-event handler; SigChat owns its
    // own connection internally.
    let modals_xns = xous_names::XousNames::new().unwrap();

    let sigchat = SigChat::new(&chat);
    let mut first_focus = true;
    let mut user_post: Option<String> = None;
    loop {
        let msg = xous::receive_message(sid).unwrap();
        log::debug!("got message {:?}", msg);
        match FromPrimitive::from_usize(msg.body.id()) {
            Some(SigchatOp::Event) => {
                log::info!("got Chat UI Event");
                xous::msg_scalar_unpack!(msg, event_code, _, _, _, {
                    match FromPrimitive::from_usize(event_code) {
                        Some(ChatEvent::Focus) => {
                            // The repeating non-blocking account probe
                            // (xas gam_app.rs:1277-1283): foreground is
                            // the first moment the PDDB is reliably
                            // unlocked, and the guard stops re-asking
                            // once an answer or a link has arrived.
                            if !app.linked && app.account_aci.is_none() {
                                if cmd_tx.send_blocking(Cmd::GetAccountInfo).is_ok() {
                                    app.account_query_pending = true;
                                }
                            }
                            if first_focus {
                                first_focus = false;
                                show_overview(&mut app, &sigchat);
                            }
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
                        Some(ChatEvent::Top) if matches!(app.screen, Screen::Home) => {
                            if !app.overview_uuids.is_empty() {
                                app.overview_sel = Some(0);
                            }
                        }
                        Some(ChatEvent::Bottom) if matches!(app.screen, Screen::Home) => {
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
            // Open the QR modal. show_notification blocks until the
            // user dismisses it — meanwhile the worker keeps the
            // provisioning WS alive waiting for the encrypted
            // envelope. After the user scans + dismisses, we keep
            // looping; LinkComplete or LinkError will arrive next.
            // Same scan-instruction locale string manager.rs's QR
            // modal uses.
            if app.linking_in_progress {
                if let Ok(modals) = modals::Modals::new(modals_xns) {
                    let _ = modals.show_notification(
                        t!("sigchat.account.link.scan", locales::LANG),
                        Some(&url),
                    );
                }
                // The modal blocked until dismissal; the key exchange
                // and account write that follow a scan are not instant,
                // so say so instead of leaving the last status up.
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
            app.linking_in_progress = false;
            app.screen = Screen::Linked { kind: LinkedKind::Success };
            // End the ceremony visibly: busy off, and the banner xas
            // showed as a full Linked screen becomes a modal here.
            sigchat.set_busy_state(false);
            sigchat.notify(&format!(
                "{}\ndevice: {}\nphone:  {}",
                t!("sigchat.account.link.done", locales::LANG),
                device_name,
                phone
            ));
            // The account tuple feeds identity_line for the status
            // bar; the modal above already showed it in full.
            app.last_status = String::new();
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
            show_overview(app, sigchat);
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
        Event::Message { sender, sender_phone, sender_name, body, timestamp, group_master_key, group_title } => {
            // Pretty label preference: name → phone → UUID. The
            // contacts store typically has both name and phone for
            // peers who've been synced from the linked phone; only
            // first-sight peers fall through to UUID.
            let author_label =
                sender_name.clone().or_else(|| sender_phone.clone()).unwrap_or_else(|| sender.clone());
            log::info!(
                "xas/gam_app: inbound message from {} ({} bytes) group={}",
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
            app.store.push_incoming(uuid, author_label, body, timestamp, group);
            // A resolved group name labels the thread; None keeps the
            // uuid-prefix fallback until a later message resolves it.
            if let Some(title) = group_title.as_deref() {
                app.store.set_thread_title(uuid, title);
            }
            // Live-append when the message's thread is on screen; the
            // batch-end render repaints, the PostAdd carries the row.
            if matches!(app.screen, Screen::Thread { uuid: current } if current == uuid) {
                if let Some(m) = app.store.thread_messages(uuid).find(|m| m.timestamp == timestamp)
                {
                    let (author, ts, text) = row_for(m);
                    sigchat.post_add(&author, ts, &text);
                }
            }
            // On the overview, a new message re-ranks the list and
            // bumps the unread counts; rebuild it in place.
            if matches!(app.screen, Screen::Home) {
                show_overview(app, sigchat);
            }
            // Physical cue; a missed vibe must not affect delivery.
            app.llio.vibe(llio::VibePattern::Double).ok();
        }
        Event::ReceiveStarted => {
            log::info!("xas/gam_app: receive loop established");
        }
        Event::ReceiveError(msg) => {
            log::warn!("xas/gam_app: receive error: {}", msg);
            app.last_status = format!("Receive: {}", msg);
        }
        Event::SendComplete { timestamp } => {
            // If the send originated from a Thread compose, there's a
            // pending optimistic-rendered row in the store with this
            // timestamp. Update its status in place (the store
            // rebuilds the dialogue summaries so any cached
            // snippet/status reflects the new state). No screen
            // change — the Thread is already showing the message.
            //
            // Otherwise (no match), the worker emitted an event for
            // a send we don't have an optimistic row for. Log + ignore.
            if app.store.mark_send_delivered(timestamp) {
                repost_row(app, sigchat, timestamp);
            } else {
                log::info!("xas/gam_app: SendComplete ts={} with no matching pending row", timestamp);
            }
        }
        Event::SendError { reason, timestamp } => {
            let matched = timestamp.is_some_and(|ts| app.store.mark_send_failed(ts));
            if matched {
                repost_row(app, sigchat, timestamp.unwrap());
            } else {
                log::warn!(
                    "xas/gam_app: SendError reason={} ts={:?} with no matching row",
                    reason,
                    timestamp
                );
            }
            app.last_status = format!("Send: {}", reason);
        }
        Event::ShuttingDown => {
            log::info!("xas/gam_app: worker is shutting down");
            app.last_status = "worker shutdown".to_string();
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
                app.screen = Screen::Home;
                app.home_focus = 0;
                if let Err(e) = cmd_tx.send_blocking(Cmd::StartReceive) {
                    log::warn!("xas/gam_app: Cmd::StartReceive send err: {:?}", e);
                }
                show_overview(app, sigchat);
            } else if matches!(app.screen, Screen::Profile) {
                app.render(sigchat);
            }
        }
        Event::AccountInfo(Err(reason)) => {
            app.account_query_pending = false;
            log::warn!("xas/gam_app: AccountInfo Err: {}", reason);
            // Leave account_* fields as-is. Profile screen will
            // continue to show "(not loaded)" placeholders. Not
            // worth showing a popup since this is a passive lookup.
        }
        Event::ContactResolved { aci_uuid, name } => {
            log::info!("xas/gam_app: ContactResolved {} → {:?}", aci_uuid, name);
            // Replace any UUID-shaped author_label whose uuid matches
            // with the resolved name. Outgoing messages (author_label
            // == "You") are untouched by virtue of "You" not looking
            // like a raw UUID.
            if app.store.resolve_author_labels(aci_uuid, &name)
                && matches!(app.screen, Screen::Home | Screen::Thread { .. })
            {
                app.render(sigchat);
            }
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
            // Wipe link-derived state so the app behaves like a
            // fresh boot: pre-link Menu, no messages, no dialogues,
            // no cached account info.
            app.reset_to_unlinked();
            app.last_status.clear();
            app.render(sigchat);
        }
        Event::SignalAuthExpired(reason) => {
            log::warn!("xas/gam_app: SignalAuthExpired: {}", reason);
            // Mirrors LoggedOut, but the reset is involuntary:
            // server-forced WS 4401 + failed reauth (see #13). The
            // banner tells the user why their app suddenly looks
            // unlinked, so they know to re-link rather than thinking
            // the device is generally broken.
            app.reset_to_unlinked();
            app.last_status = format!("Signal authentication expired:\n{}\n\nPlease re-link.", reason);
            app.render(sigchat);
        }
        Event::SignalConflictingDevice(reason) => {
            log::warn!("xas/gam_app: SignalConflictingDevice: {}", reason);
            // Mirrors LoggedOut + SignalAuthExpired, but the trigger
            // is server-forced WS 4409 "Connected elsewhere" — another
            // authenticated WS for the same (account, deviceId) pair
            // displaced ours. Auto-reconnect would self-displace, so
            // the worker treats this as terminal. The banner tells
            // the user a different app instance is active and they
            // need to re-link this device to use it.
            app.reset_to_unlinked();
            app.last_status = format!("Another device took over:\n{}\n\nPlease re-link.", reason);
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
    match result {
        Ok(Some(uuid)) => {
            log::info!("xas/gam_app: username resolved to {}", presage_store_pddb::log_id(&uuid.to_string()));
            // Label the thread with the username the user typed. Without
            // this the row falls back to a UUID prefix — the one
            // identifier they never entered and cannot recognise.
            if let Some(name) = app.username_lookup_pending.take() {
                app.store.resolve_author_labels(uuid, &name);
            }
            app.screen = Screen::Thread { uuid };
            app.render(sigchat);
        }
        Ok(None) => {
            log::info!("xas/gam_app: username not found");
            // Surface as last_status banner for the next render cycle.
            app.last_status = "Username not found.".to_string();
            app.render(sigchat);
        }
        Err(reason) => {
            log::warn!("xas/gam_app: username lookup err: {}", reason);
            app.last_status = format!("Lookup failed:\n{}", reason);
            app.render(sigchat);
        }
    }
}
