mod api;
#[cfg(any(target_os = "xous", test))]
mod clock;
mod dialogue;
mod draft;
#[cfg(any(target_os = "xous", test))]
mod log_filter;
mod msgreq;
mod store;
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use api::*;
use async_channel::{Sender, bounded};
use chat::{Chat, Event as ChatEvent};
use gam::MenuPayload;
use num_traits::*;
use presage_store_pddb::{KvBackend, PddbStore, SYSTEM_BASIS};
use sigchat::{SigChat, t};
use uuid::Uuid;
use xous::{CID, Message};
use xous_ipc::Buffer;
use xous_signal_worker::{Cmd, Event, clock_ms, mark, mark_at, run_signal_worker};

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

const CHAN_CAP: usize = 16;
const ENTER: usize = 0x0d;

use crate::dialogue::{SendStatus, ThreadMessage};
use crate::msgreq::{GateOutcome, PendingMsg, RequestStore};
use crate::store::MessageStore;

#[derive(Clone, PartialEq, Eq, Debug)]
enum Screen {
    Boot,
    Menu,
    Linking,
    Wiping,
    Home,
    Thread { uuid: Uuid },
    Lookup,
}

#[cfg(feature = "pddb-real")]
fn build_store() -> (PddbStore, bool, Arc<dyn KvBackend>) {
    match presage_store_pddb::PddbBackend::connect() {
        Ok(b) => {
            log::info!("sigchat: store=PDDB (real)");
            let backend: Arc<dyn KvBackend> = Arc::new(presage_store_pddb::SkipUnchanged::new(Arc::new(b)));
            (PddbStore::new(backend.clone()), true, backend)
        }
        Err(e) => {
            log::warn!("sigchat: PDDB connect failed ({}); running without a store", e);
            let backend: Arc<dyn KvBackend> = Arc::new(presage_store_pddb::NoBackend);
            (PddbStore::new(backend.clone()), false, backend)
        }
    }
}

#[cfg(not(feature = "pddb-real"))]
fn build_store() -> (PddbStore, bool, Arc<dyn KvBackend>) {
    log::info!("sigchat: store=mock");
    let backend: Arc<dyn KvBackend> = Arc::new(presage_store_pddb::MockBackend::new());
    (PddbStore::new(backend.clone()), false, backend)
}

#[cfg(target_os = "xous")]
fn network_up() -> bool {
    static NET: std::sync::OnceLock<net::NetManager> = std::sync::OnceLock::new();
    NET.get_or_init(net::NetManager::new).get_ipv4_config().is_some()
}

#[cfg(not(target_os = "xous"))]
fn network_up() -> bool { true }

const THREAD_CAPACITY: usize = 5;
const INBOX_CAPACITY: usize = 50;

struct AppStub {
    screen: Screen,
    linked: bool,
    store: MessageStore,
    llio: llio::Llio,
    last_status: String,
    linking_in_progress: bool,
    account_device_name: Option<String>,
    account_aci: Option<String>,
    account_phone: Option<String>,
    account_query_pending: bool,
    username_lookup_pending: Option<String>,
    overview_uuids: Vec<Uuid>,
    overview_sel: Option<usize>,
    boot_ts: u64,
    boot_servers_ts: Option<u64>,
    boot_account_ts: Option<u64>,
    boot_device_ts: Option<u64>,
    boot_account_noted: Option<&'static str>,
    last_status_one_shot: bool,
    failed_send: Option<u64>,
    localtime: llio::LocalTime,
    tz_offset_ms: Option<i64>,
    held: VecDeque<Held>,
    hold_attempted: HashSet<Uuid>,
    hold_tx: Sender<u64>,
    reqs: RequestStore,
    wipe_quit_pending: bool,
    link_refused: bool,
    account_unreadable: bool,
    unmarked_rows: Vec<u64>,
    pddb: pddb::Pddb,
    bases_looked: Vec<Vec<String>>,
    draft: draft::Draft,
    refused: Option<Refused>,
}

struct Refused {
    thread: Uuid,
    at: u64,
    text: String,
}

impl AppStub {
    fn new(hold_tx: Sender<u64>, kv_backend: Arc<dyn KvBackend>) -> Self {
        let xns = xous_names::XousNames::new().unwrap();
        AppStub {
            screen: Screen::Menu,
            linked: false,
            store: MessageStore::new(THREAD_CAPACITY, INBOX_CAPACITY),
            llio: llio::Llio::new(&xns),
            last_status: String::new(),
            linking_in_progress: false,
            account_device_name: None,
            account_aci: None,
            account_phone: None,
            account_query_pending: false,
            username_lookup_pending: None,
            overview_uuids: Vec::new(),
            overview_sel: None,
            boot_ts: 0,
            boot_servers_ts: None,
            boot_account_ts: None,
            boot_device_ts: None,
            boot_account_noted: None,
            last_status_one_shot: false,
            failed_send: None,
            localtime: llio::LocalTime::new(),
            tz_offset_ms: None,
            held: VecDeque::new(),
            hold_attempted: HashSet::new(),
            hold_tx,
            reqs: RequestStore::new(kv_backend),
            wipe_quit_pending: false,
            link_refused: false,
            account_unreadable: false,
            unmarked_rows: Vec::new(),
            pddb: pddb::Pddb::new(),
            bases_looked: Vec::new(),
            draft: draft::Draft::default(),
            refused: None,
        }
    }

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

    fn set_transient_hint(&mut self, text: impl Into<String>) {
        self.last_status = text.into();
        self.last_status_one_shot = true;
    }

    fn set_persistent_status(&mut self, text: impl Into<String>) {
        self.last_status = text.into();
        self.last_status_one_shot = false;
    }

    fn clear_status(&mut self) {
        self.last_status.clear();
        self.last_status_one_shot = false;
    }

    fn clear_stale_hint(&mut self) {
        if self.last_status_one_shot {
            self.last_status.clear();
            self.last_status_one_shot = false;
        }
    }

    fn reset_to_unlinked(&mut self) {
        self.linked = false;
        self.store.clear();
        self.linking_in_progress = false;
        self.username_lookup_pending = None;
        self.account_device_name = None;
        self.account_aci = None;
        self.account_phone = None;
        self.overview_uuids.clear();
        self.overview_sel = None;
        self.held.clear();
        self.hold_attempted.clear();
        self.screen = Screen::Menu;
        self.wipe_quit_pending = false;
        self.link_refused = false;
        self.account_unreadable = false;
        self.refused = None;
    }

    fn status_base(&self) -> &'static str {
        if self.account_unreadable {
            return "sigchat (account error)";
        }
        let looking_up = self.username_lookup_pending.is_some();
        status_base_text(self.linked, self.account_query_pending, self.account_phone.is_some(), looking_up)
    }

    fn peer_label(&self, uuid: Uuid) -> Option<String> {
        self.store
            .dialogues()
            .iter()
            .find(|d| d.uuid == uuid)
            .map(|d| d.display_name.clone())
            .or_else(|| self.store.peer_username(uuid).map(|s| s.to_string()))
    }

    fn render(&mut self, sigchat: &SigChat) {
        let peer = match self.screen {
            Screen::Thread { uuid } => self.peer_label(uuid),
            _ => None,
        };
        let peer_ident = match self.screen {
            Screen::Thread { uuid } => {
                let parts: Vec<&str> = vec![self.store.peer_username(uuid), self.store.peer_phone(uuid)]
                    .into_iter()
                    .flatten()
                    .collect();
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
        if !self.linking_in_progress && !matches!(self.screen, Screen::Wiping) {
            sigchat.set_status_text(&status);
        }
        sigchat.set_status_idle_text(&status);
        sigchat.redraw();
        for ts in self.unmarked_rows.drain(..) {
            mark("recv-row", ts);
        }
        if self.last_status_one_shot {
            self.last_status.clear();
            self.last_status_one_shot = false;
        }
    }
}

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

fn status_base_text(linked: bool, query_pending: bool, phone_loaded: bool, looking_up: bool) -> &'static str {
    if (linked && phone_loaded) || looking_up {
        "sigchat"
    } else if query_pending || linked {
        "sigchat (linking...)"
    } else {
        "sigchat (unlinked)"
    }
}

fn status_label(status: SendStatus) -> &'static str {
    match status {
        SendStatus::Pending => "sending",
        SendStatus::Sent => "sent",
        SendStatus::Delivered => "delivered",
        SendStatus::Failed => "NOT SENT",
        SendStatus::Unconfirmed => "NOT CONFIRMED",
    }
}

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

const AUTHOR_HEADER_SUFFIX: &str = ":";

const HEADER_PX_BUDGET: usize = 260;

fn bold_px(s: &str) -> usize {
    s.chars()
        .map(|c| {
            let g = blitstr2::style_glyph(locales::LANG, c, &blitstr2::GlyphStyle::Bold);
            g.wide as usize + g.kern as usize
        })
        .sum()
}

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

fn local_offset_ms_from(local_ms: i64, utc_ms: i64) -> Option<i64> {
    let raw = local_ms - utc_ms;
    let off = (raw + 30_000).div_euclid(60_000) * 60_000;
    if off.abs() > 14 * 3_600_000 + 60_000 { None } else { Some(off) }
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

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
    if off == 0 {
        out.push('Z');
    }
    out
}

fn author_header(m: &ThreadMessage, store: &MessageStore) -> String {
    format!("{}{}", fit_bold(&author_display(m, store), AUTHOR_HEADER_SUFFIX), AUTHOR_HEADER_SUFFIX)
}

fn footer_time(msg_ms: u64, offset_ms: Option<i64>) -> String {
    let off = offset_ms.unwrap_or(0);
    let ms_of_day = (msg_ms as i64 + off).rem_euclid(86_400_000);
    let hh = ms_of_day / 3_600_000;
    let mm = (ms_of_day % 3_600_000) / 60_000;
    let mut out = format!("{:02}:{:02}", hh, mm);
    if off == 0 {
        out.push('Z');
    }
    out
}

fn status_marks(status: SendStatus) -> &'static str {
    match status {
        SendStatus::Pending => "sending",
        SendStatus::Sent => "\u{2714}",
        SendStatus::Delivered => "\u{2714}\u{2714}",
        SendStatus::Failed => "\u{274C} not sent",
        SendStatus::Unconfirmed => "? not confirmed",
    }
}

fn outgoing_footer(m: &ThreadMessage, offset_ms: Option<i64>) -> String {
    format!("{} {}", footer_time(m.timestamp, offset_ms), status_marks(m.status))
}

type ThreadRow = (String, u64, Option<String>, String, Option<String>);

fn row_for(m: &ThreadMessage, store: &MessageStore, offset_ms: Option<i64>) -> ThreadRow {
    if m.outgoing {
        ("You".to_string(), m.timestamp, None, m.body.clone(), Some(outgoing_footer(m, offset_ms)))
    } else {
        (
            format!("@{}", m.author_label),
            m.timestamp,
            Some(author_header(m, store)),
            m.body.clone(),
            Some(footer_time(m.timestamp, offset_ms)),
        )
    }
}

fn with_refused_line(mut rows: Vec<ThreadRow>, refused: Option<&Refused>, uuid: Uuid) -> Vec<ThreadRow> {
    if let Some(r) = refused.filter(|r| r.thread == uuid) {
        rows.push((SYSTEM_AUTHOR.to_string(), r.at, None, r.text.clone(), None));
    }
    rows_in_draw_order(rows)
}

fn log_thread_render(uuid: Uuid, ts: u64, header: Option<&str>, text: &str, footer: Option<&str>) {
    let dir = match (header, footer) {
        (Some(_), _) => "in",
        (None, Some(_)) => "out",
        (None, None) => "-",
    };
    log::info!(
        "sigchat/render: thread uuid={} ts={} dir={} header={} text={} footer=\"{}\"",
        presage_store_pddb::log_id(&uuid.to_string()),
        ts,
        dir,
        presage_store_pddb::log_private(header.unwrap_or("")),
        presage_store_pddb::log_private(text),
        footer.unwrap_or("").replace('\u{a0}', " ").replace('\n', "\\n"),
    );
}

fn starts_new_date(ts: u64, prev_ts: Option<u64>, offset_ms: Option<i64>) -> bool {
    match prev_ts {
        None => true,
        Some(prev) => local_day(ts, offset_ms) != local_day(prev, offset_ms),
    }
}

fn local_day(ts_ms: u64, offset_ms: Option<i64>) -> i64 {
    (ts_ms as i64 + offset_ms.unwrap_or(0)).div_euclid(86_400_000)
}

fn date_separator_text(ts_ms: u64, offset_ms: Option<i64>) -> String {
    let (y, mo, d) = civil_from_days(local_day(ts_ms, offset_ms));
    format!("{:04}-{:02}-{:02}", y, mo, d)
}

const SYSTEM_AUTHOR: &str = "sigchat";

fn rows_in_draw_order(mut rows: Vec<ThreadRow>) -> Vec<ThreadRow> {
    rows.sort_by_key(|row| row.1);
    rows
}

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

fn log_mark(ts: u64, peer: Option<Uuid>, status: &str, cause: &str) {
    log::info!(
        "sigchat/mark: ts={} peer={} status={} cause={}",
        ts,
        peer.map(|u| presage_store_pddb::log_id(&u.to_string())).unwrap_or_else(|| "?".to_string()),
        status,
        cause,
    );
}

fn log_mark_dropped(ts: u64, status: &str) {
    log::info!("sigchat/mark: ts={} DROPPED status={} reason=no-matching-row", ts, status);
}

const THREAD_DIALOGUE: &str = "thread";

fn open_thread(app: &mut AppStub, sigchat: &SigChat, uuid: Uuid) {
    app.clear_stale_hint();
    if app.reqs.is_pending(uuid) {
        open_pending_thread(app, sigchat, uuid);
        return;
    }
    app.store.mark_thread_read(uuid);
    sigchat.set_post_style(chat::GlyphStyle::Regular, true);
    sigchat.dialogue_set(Some(THREAD_DIALOGUE));
    sigchat.author_right_align("You");
    let offset_ms = app.tz_offset_ms;
    let rows = app.store.thread_messages(uuid).map(|m| row_for(m, &app.store, offset_ms)).collect();
    let rows = with_refused_line(rows, app.refused.as_ref(), uuid);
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

const MSGREQ_INSTRUCTION_BAR: &str = "New contact. Not yet in your contacts.\n\
RIGHT: accept  DOWN: delete  UP: info\n\
Accepting shares your name and profile\n\
photo with this sender.";

const MSGREQ_BAR_TS: u64 = u64::MAX;

const MSGREQ_DELETE_CONFIRM: &str = "Delete this message request?\n\nYou will not see its messages again. The sender is not told and can write again.";

fn open_pending_thread(app: &mut AppStub, sigchat: &SigChat, uuid: Uuid) {
    sigchat.set_post_style(chat::GlyphStyle::Regular, true);
    sigchat.dialogue_set(Some(THREAD_DIALOGUE));
    sigchat.author_right_align("You");
    let offset_ms = app.tz_offset_ms;
    let rows = app
        .reqs
        .pending(uuid)
        .map(|p| {
            p.msgs.iter().map(|pm| row_for(&pm.to_thread_message(uuid), &app.store, offset_ms)).collect()
        })
        .unwrap_or_default();
    let rows = with_refused_line(rows, app.refused.as_ref(), uuid);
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
    sigchat.post_add_full(SYSTEM_AUTHOR, MSGREQ_BAR_TS, MSGREQ_INSTRUCTION_BAR, None, None, true);
    app.screen = Screen::Thread { uuid };
    app.render(sigchat);
}

fn msgreq_accept_into_store(store: &mut MessageStore, reqs: &mut RequestStore, uuid: Uuid, cause: &str) {
    let drained = reqs.accept(uuid);
    log::info!(
        "sigchat/msgreq: uuid={} state=accepted cause={} drained={}",
        presage_store_pddb::log_id(&uuid.to_string()),
        cause,
        drained.len(),
    );
    for pm in drained {
        store.push_incoming(uuid, pm.author_label, pm.body, pm.timestamp, pm.group);
    }
}

fn msgreq_delete_confirm(app: &mut AppStub, sigchat: &SigChat, uuid: Uuid) {
    if !deletes_request(sigchat.confirm_no_first(MSGREQ_DELETE_CONFIRM)) {
        return;
    }
    app.reqs.reject(uuid);
    app.refused = app.refused.take().filter(|r| r.thread != uuid);
    log::info!(
        "sigchat/msgreq: uuid={} state=rejected cause=dpad-down",
        presage_store_pddb::log_id(&uuid.to_string()),
    );
    show_overview(app, sigchat);
}

fn deletes_request(answer: Option<bool>) -> bool { answer == Some(true) }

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

fn nbsp(s: &str) -> String { s.replace(' ', "\u{a0}") }

fn flatten(s: &str) -> String { s.split_whitespace().collect::<Vec<_>>().join(" ") }

fn fit(s: &str, width: usize) -> String {
    let count = s.chars().count();
    if count > width {
        let mut out: String = s.chars().take(width.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        let mut out = s.to_string();
        out.extend(std::iter::repeat_n('\u{a0}', width - count));
        out
    }
}

fn fit_right(s: &str, width: usize) -> String {
    let count = s.chars().count();
    if count >= width {
        return fit(s, width);
    }
    let mut out = "\u{a0}".repeat(width - count);
    out.push_str(s);
    out
}

fn overview_line2(d: &crate::dialogue::DialogueSummary) -> String {
    let label = if d.last_msg_outgoing { status_label(d.last_msg_status) } else { "" };
    let snippet = flatten(&d.last_msg_snippet);
    let badge = if d.unread_count > 0 { format!("({})", d.unread_count.min(99)) } else { String::new() };
    let label_width = label.len().max(9) + 1;
    format!("  {}{}{}", fit(label, label_width), fit(&snippet, 31 - label_width), fit_right(&badge, 5))
}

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

const OVERVIEW_META_AUTHOR: &str = "sigchat";

fn show_overview(app: &mut AppStub, sigchat: &SigChat) {
    app.clear_stale_hint();
    sigchat.set_post_style(chat::GlyphStyle::Monospace, false);
    sigchat.dialogue_set(Some("overview"));
    app.overview_uuids.clear();
    app.overview_sel = None;
    let now_ms = unix_now_ms();
    let mut rows: Vec<(Uuid, u64, String)> =
        app.store.dialogues().iter().map(|d| (d.uuid, d.last_msg_ts, overview_row(d, now_ms))).collect();
    for (uuid, p) in app.reqs.pending_threads() {
        let name = request_display_name(&app.store, uuid, p);
        rows.push((uuid, p.last_ts(), request_overview_row(&name, p, now_ms)));
    }
    rows.sort_by_key(|&(_, ts, _)| ts);
    if rows.is_empty() {
        sigchat.post_add(
            OVERVIEW_META_AUTHOR,
            unix_now_ms(),
            "No conversations yet. F1: account and linking. F3: new message. F4: help and message states.",
        );
    }
    for (i, (uuid, _ts, text)) in rows.into_iter().enumerate() {
        app.overview_uuids.push(uuid);
        sigchat.post_add("overview", (i + 1) as u64, &text);
    }
    for d in app.store.dialogues() {
        log::info!(
            "sigchat/render: overview uuid={} ts={} state={:?} unread={} snippet={}",
            presage_store_pddb::log_id(&d.uuid.to_string()),
            d.last_msg_ts,
            if d.last_msg_outgoing { status_label(d.last_msg_status) } else { "received" },
            d.unread_count,
            presage_store_pddb::log_private(&d.last_msg_snippet),
        );
    }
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

fn overview_step(sel: Option<usize>, delta: isize, last: usize) -> usize {
    match (sel, delta) {
        (None, _) => last,
        (Some(s), d) if d < 0 => s.saturating_sub(1),
        (Some(s), _) => (s + 1).min(last),
    }
}

fn overview_move(app: &mut AppStub, delta: isize) {
    if app.overview_uuids.is_empty() {
        return;
    }
    app.overview_sel = Some(overview_step(app.overview_sel, delta, app.overview_uuids.len() - 1));
}

fn overview_resolve(uuids: &[Uuid], idx: usize) -> Option<Uuid> { uuids.get(idx).copied() }

fn selected(app: &AppStub) -> Option<Uuid> {
    let last = app.overview_uuids.len().checked_sub(1)?;
    overview_resolve(&app.overview_uuids, app.overview_sel.unwrap_or(last))
}

fn open_selected(app: &mut AppStub, sigchat: &SigChat) {
    if let Some(uuid) = selected(app) {
        open_thread(app, sigchat, uuid);
    }
}

const BOOT_LOGO: &str = r"     _            _           _
 ___(_) __ _  ___| |__   __ _| |_
/ __| |/ _` |/ __| '_ \ / _` | __|
\__ \ | (_| | (__| | | | (_| | |_
|___/_|\__, |\___|_| |_|\__,_|\__|
       |___/";

const BOOT_RULE_COLS: usize = 32;

fn boot_line(label: &str, value: &str) -> String {
    let fixed = 2 + label.chars().count() + 2 + value.chars().count();
    let dots = BOOT_RULE_COLS.saturating_sub(fixed).max(2);
    format!("> {} {} {}", label, ".".repeat(dots), value)
}

fn boot_subline(label: &str, value: &str) -> String {
    let fixed = 4 + label.chars().count() + 2 + value.chars().count();
    let dots = BOOT_RULE_COLS.saturating_sub(fixed).max(2);
    format!("    {} {} {}", label, ".".repeat(dots), value)
}

const SIGNAL_SERVICE_HOST: &str = "chat.signal.org";

fn boot_post(app: &mut AppStub, sigchat: &SigChat, text: &str) {
    app.boot_ts += 1;
    sigchat.post_add("boot", app.boot_ts, &nbsp(text));
}

fn boot_update(sigchat: &SigChat, ts: u64, text: &str) { sigchat.post_add("boot", ts, &nbsp(text)); }

fn boot_pddb_line(store_mounted: bool, basis: &str) -> String {
    if store_mounted { boot_line("pddb", basis) } else { boot_line("pddb", "not mounted") }
}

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
    boot_post(app, sigchat, &boot_pddb_line(store_mounted, SYSTEM_BASIS));
    boot_post(app, sigchat, &boot_line("signal status", "off"));
    app.boot_servers_ts = Some(app.boot_ts);
    boot_post(app, sigchat, &boot_subline("address", SIGNAL_SERVICE_HOST));
    app.render(sigchat);
}

fn boot_ready(app: &mut AppStub, sigchat: &SigChat) {
    boot_post(
        app,
        sigchat,
        &format!("{}\npress [enter] to open the conversation list", "-".repeat(BOOT_RULE_COLS)),
    );
}

fn boot_no_account(app: &mut AppStub, sigchat: &SigChat) {
    if !matches!(app.screen, Screen::Boot) || app.linked {
        return;
    }
    let (value, hint) = if app.account_unreadable {
        ("(cannot be read)", "nothing was deleted\nrestart the device to try again")
    } else {
        ("(not linked)", "press [F1] to link this device\npress [enter] for the app")
    };
    if app.boot_account_noted.replace(value) == Some(value) {
        return;
    }
    let (line, hint) = (boot_line("account", value), format!("{}\n{}", "-".repeat(BOOT_RULE_COLS), hint));
    match app.boot_account_ts {
        Some(ts) => {
            boot_update(sigchat, ts, &line);
            boot_update(sigchat, ts + 1, &hint);
        }
        None => {
            boot_post(app, sigchat, &line);
            app.boot_account_ts = Some(app.boot_ts);
            boot_post(app, sigchat, &hint);
        }
    }
}

fn boot_account_lines(app: &mut AppStub, sigchat: &SigChat) {
    let phone = app.account_phone.clone().unwrap_or_else(|| "?".to_string());
    let device = app.account_device_name.clone().unwrap_or_else(|| "?".to_string());
    let account = boot_line("account", &phone);
    match app.boot_account_ts {
        Some(ts) => {
            boot_update(sigchat, ts, &account);
            if app.boot_account_noted.take().is_some() {
                boot_update(sigchat, ts + 1, "press [enter] for the app");
            }
        }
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

fn account_menu_labels() -> Vec<String> {
    ["Profile info", "Link new account", "Wipe and quit"].iter().map(|s| s.to_string()).collect()
}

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
        Some(2) => wipe_and_quit(app, sigchat, cmd_tx, WIPE_CONFIRM_QUERY),
        _ => {}
    }
}

const PHONE_NUMBER_TEXT: &str =
    "Phone numbers alone cannot start\na chat here yet. Use a username\nlike name.1234, or a uuid.";

const NO_RECIPIENT_TEXT: &str = "This is neither a username nor an account identifier.\n\nEnter a Signal username such as name.1234, or an account identifier (uuid).";

fn no_recipient_text(input: &str) -> &'static str {
    let digits = input.chars().any(|c| c.is_ascii_digit());
    let phone = digits && input.chars().all(|c| c.is_ascii_digit() || "+-./() ".contains(c));
    if phone { PHONE_NUMBER_TEXT } else { NO_RECIPIENT_TEXT }
}

fn new_message(app: &mut AppStub, sigchat: &SigChat, cmd_tx: &Sender<Cmd>) {
    let input = match sigchat.text_modal("To: username (name.1234) or uuid", None) {
        Some(text) => text.trim().to_string(),
        None => return,
    };
    if input.is_empty() {
        return;
    }
    if let Ok(uuid) = Uuid::parse_str(&input) {
        app.reqs.note_exempt(uuid, "f3-new-chat");
        open_thread(app, sigchat, uuid);
        return;
    }
    if input.contains('.') && !input.starts_with('+') {
        if app.linking_in_progress {
            sigchat.notify("Still busy with a link. Try again when that is done.");
            return;
        }
        app.username_lookup_pending = Some(input.clone());
        app.set_persistent_status("looking up username ...");
        show_lookup(app, sigchat, &input);
        if cmd_tx.send_blocking(Cmd::ResolveUsername(input)).is_err() {
            app.username_lookup_pending = None;
            app.clear_status();
            show_overview(app, sigchat);
            sigchat.notify("Worker unavailable.");
        }
    } else {
        sigchat.notify(no_recipient_text(&input));
    }
}

fn show_lookup(app: &mut AppStub, sigchat: &SigChat, username: &str) {
    sigchat.set_post_style(chat::GlyphStyle::Regular, false);
    sigchat.dialogue_set(Some("lookup"));
    sigchat.post_add(
        SYSTEM_AUTHOR,
        unix_now_ms(),
        &format!("Looking up {username}. The conversation opens when it is found; wait until then to write. F2: back to the list."),
    );
    app.screen = Screen::Lookup;
    app.render(sigchat);
}

const HELP_TIME_AND_MARKS: &str = "Time and delivery marks:\n\nA time that ends in Z is UTC (\"17:20Z\" means 17:20 UTC). To see your own time, choose 'Set timezone' in Preferences.\n\nOne check: the server accepted your message. Two checks: their device has it, which is the last state you will see. \"not sent\" with a cross means it failed. \"not confirmed\": it may have arrived.";

const HELP_FIRST_STEPS: &str = "sigchat: Signal for Precursor.\n\nFirst time: press F1, pick 'Link new\naccount', then on your phone: Signal >\nSettings > Linked devices > Link new\ndevice, and scan the QR.\n\nYour chats are the home list.\nup / down : pick a chat\nright or Enter : open it\nF2 : back to the list\n\nIn a chat: type, then Enter to send.";

const HELP_KEYS: &str = "Keys:\nF1 : account and settings\nF2 : chat list (home)\nF3 : new message, by username\nF4 : this help\nleft : app menu\ncenter key : system menu\n\nIn a message request: right accepts, down asks to delete, up shows who is asking.\n\nWi-Fi is set in shellchat: wlan setssid, setpass, save.";

const HELP_STATES: &str = "Message state (yours):\nsending : leaving this device\nsent : Signal's server has it\ndelivered : their device has it\nNOT SENT : failed, try again\nNOT CONFIRMED : no answer came,\nit may have arrived,\nask before you send it again\n\ndelivered is the last state. Signal\nread receipts are optional and most\npeers here never send them, so\ndelivered means done.";

fn show_help(sigchat: &SigChat) {
    sigchat.notify(HELP_FIRST_STEPS);
    sigchat.notify(HELP_STATES);
    sigchat.notify(HELP_TIME_AND_MARKS);
    sigchat.notify(HELP_KEYS);
    sigchat.notify_qr(
        "Full FAQ:\nscan to open on your phone",
        "https://github.com/betrusted-io/sigchat/blob/main/FAQ.md",
    );
}

const ACCOUNT_UNREADABLE_TEXT: &str = "sigchat cannot read the account stored on this device.\n\nNothing was deleted, and the account may still be good. Restart the device, enter your PIN when asked, and open sigchat again.";

fn start_link(app: &mut AppStub, sigchat: &SigChat, cmd_tx: &Sender<Cmd>) {
    match look_and_log(&app.pddb) {
        Ok(found) if refuses_link(&found) => {
            log::info!("sigchat/basis: link refused");
            sigchat.notify(&elsewhere_text(&found).unwrap_or_default());
            return;
        }
        Ok(_) => {}
        Err(e) => {
            log::warn!("sigchat/basis: link refused, look failed: {:?}", e);
            sigchat.notify(LOOK_FAILED_TEXT);
            return;
        }
    }
    if app.account_unreadable {
        sigchat.notify(ACCOUNT_UNREADABLE_TEXT);
        return;
    }
    if app.link_refused {
        wipe_and_quit(app, sigchat, cmd_tx, RELINK_CONFIRM_QUERY);
        return;
    }
    if app.linked {
        sigchat.notify("Already linked.");
        return;
    }
    let name = sigchat.device_name_modal();
    app.linking_in_progress = true;
    app.screen = Screen::Linking;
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

const LINK_REFUSED_TEXT: &str = "sigchat: Signal refuses this device.\n\nOn your phone, open Signal > Settings > Linked devices. If this device is still listed, wait: sigchat keeps trying.\n\nIf it is not listed, link again: press F1 and pick 'Link new account'.\n\nNothing stored here has been deleted.";

const RELINK_CONFIRM_QUERY: &str = "Link again?\n\nOnly if your phone no longer lists this device. This deletes the old account, keys, contacts and messages from this device and cannot be undone.\n\nThen restart the device and pick 'Link new account' again.";

const WIPE_CONFIRM_QUERY: &str = "Wipe and quit?\n\nThis permanently deletes your\nlinked account, keys, contacts,\nprofiles and message history\nfrom this device, then closes\nsigchat. This cannot be undone.";

fn wipe_and_quit(app: &mut AppStub, sigchat: &SigChat, cmd_tx: &Sender<Cmd>, query: &str) {
    match sigchat.confirm_no_first(query) {
        Some(true) => {
            app.screen = Screen::Wiping;
            app.wipe_quit_pending = true;
            sigchat.set_busy_state(true);
            sigchat.set_status_text("Wiping Signal data, please wait...");
            if cmd_tx.send_blocking(Cmd::Logout).is_err() {
                log::info!("sigchat/wipe: the worker has stopped already");
                logged_out(app, sigchat);
            }
        }
        Some(false) => sigchat.notify("Wipe cancelled. Nothing was deleted."),
        None => log::warn!("sigchat/wipe: confirm modal failed; wipe cancelled"),
    }
}

fn logged_out(app: &mut AppStub, sigchat: &SigChat) {
    flush_holds(app, sigchat, FlushCause::Terminal);
    let wipe_quit = app.wipe_quit_pending;
    app.reqs.clear();
    app.reset_to_unlinked();
    app.clear_status();
    if wipe_quit {
        finish_wipe_and_quit(app, sigchat);
    } else {
        app.render(sigchat);
    }
}

fn is_sigchat_owned_dict(name: &str) -> bool { name.starts_with("signal.") || name.starts_with("sigchat.") }

trait WipeStorage {
    fn bases(&self) -> Vec<String>;
    fn dicts(&self, basis: Option<&str>) -> std::io::Result<Vec<String>>;
    fn keys(&self, dict: &str, basis: &str) -> std::io::Result<Vec<String>>;
    fn delete_dict(&self, dict: &str, basis: &str) -> std::io::Result<()>;
}

impl WipeStorage for pddb::Pddb {
    fn bases(&self) -> Vec<String> { self.list_basis() }

    fn dicts(&self, basis: Option<&str>) -> std::io::Result<Vec<String>> { self.list_dict(basis) }

    fn keys(&self, dict: &str, basis: &str) -> std::io::Result<Vec<String>> {
        match self.list_keys(dict, Some(basis)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            listed => listed,
        }
    }

    fn delete_dict(&self, dict: &str, basis: &str) -> std::io::Result<()> {
        pddb::Pddb::delete_dict(self, dict, Some(basis))
    }
}

#[derive(Debug, PartialEq)]
enum Wipe {
    Complete,
    StorageLocked,
    Left(usize),
    Unchecked,
}

fn wipe_every_open_basis(storage: &impl WipeStorage) -> Wipe {
    let bases = storage.bases();
    if !bases.iter().any(|b| b == SYSTEM_BASIS) {
        return Wipe::StorageLocked;
    }
    for basis in &bases {
        match storage.dicts(Some(basis)) {
            Ok(dicts) => {
                for dict in dicts.iter().filter(|d| is_sigchat_owned_dict(d)) {
                    if let Err(e) = storage.delete_dict(dict, basis) {
                        log::warn!("sigchat/wipe: delete_dict({}) failed: {:?}", dict, e);
                    }
                }
            }
            Err(e) => log::warn!("sigchat/wipe: list_dict failed: {:?}", e),
        }
    }
    match storage.dicts(None) {
        Ok(dicts) if storage.bases() == bases => {
            match dicts.iter().filter(|d| is_sigchat_owned_dict(d)).count() {
                0 => Wipe::Complete,
                left => Wipe::Left(left),
            }
        }
        Ok(_) => Wipe::Unchecked,
        Err(e) => {
            log::warn!("sigchat/wipe: last list_dict failed: {:?}", e);
            Wipe::Unchecked
        }
    }
}

#[derive(Debug, PartialEq)]
enum Elsewhere {
    Nothing,
    Leftovers(Vec<String>),
    OnlyThere(Vec<String>),
    SystemLocked,
}

fn look_elsewhere(storage: &impl WipeStorage) -> std::io::Result<Elsewhere> {
    let bases = storage.bases();
    if bases.is_empty() {
        return Ok(Elsewhere::Nothing);
    }
    if !bases.iter().any(|b| b == SYSTEM_BASIS) {
        return Ok(Elsewhere::SystemLocked);
    }
    let mut holding = Vec::new();
    for basis in bases.iter().filter(|b| *b != SYSTEM_BASIS) {
        for dict in storage.dicts(Some(basis))?.iter().filter(|d| d.starts_with("signal.")) {
            if !storage.keys(dict, basis)?.is_empty() {
                holding.push(basis.clone());
                break;
            }
        }
    }
    if holding.is_empty() {
        return Ok(Elsewhere::Nothing);
    }
    let linked = storage.keys("signal.state", SYSTEM_BASIS)?.iter().any(|k| k == "registration");
    Ok(if linked { Elsewhere::Leftovers(holding) } else { Elsewhere::OnlyThere(holding) })
}

fn look_and_log(storage: &impl WipeStorage) -> std::io::Result<Elsewhere> {
    let start = std::time::Instant::now();
    let found = look_elsewhere(storage)?;
    log::info!("{}", look_line(start.elapsed().as_millis(), &found));
    Ok(found)
}

fn look_line(ms: u128, found: &Elsewhere) -> String {
    let (word, bases) = match found {
        Elsewhere::Nothing => ("nothing", 0),
        Elsewhere::Leftovers(bases) => ("leftovers", bases.len()),
        Elsewhere::OnlyThere(bases) => ("only-there", bases.len()),
        Elsewhere::SystemLocked => ("system-locked", 0),
    };
    format!("sigchat/basis: look ms={} found={} bases={}", ms, word, bases)
}

fn look_once(storage: &impl WipeStorage, looked: &mut Vec<Vec<String>>) -> std::io::Result<Elsewhere> {
    let mut bases = storage.bases();
    bases.sort();
    if looked.contains(&bases) {
        return Ok(Elsewhere::Nothing);
    }
    let found = look_and_log(storage)?;
    looked.push(bases);
    Ok(found)
}

fn refuses_link(found: &Elsewhere) -> bool {
    matches!(found, Elsewhere::OnlyThere(_) | Elsewhere::SystemLocked)
}

fn elsewhere_text(found: &Elsewhere) -> Option<String> {
    match found {
        Elsewhere::Nothing => None,
        Elsewhere::Leftovers(bases) => Some(format!(
            "Signal data also lies in the PDDB basis {}.\n\nsigchat uses only the system basis now, and the account that is there. The data in the other basis is not used. Nothing was deleted.",
            basis_names(bases)
        )),
        Elsewhere::OnlyThere(bases) => Some(format!(
            "Signal data lies in the PDDB basis {}, and the system basis has no account.\n\nsigchat uses only the system basis now. Nothing was deleted. Before you link, lock that basis, or delete the data with 'Wipe and quit'.",
            basis_names(bases)
        )),
        Elsewhere::SystemLocked => Some(SYSTEM_LOCKED_TEXT.to_string()),
    }
}

fn basis_names(bases: &[String]) -> String {
    let names = bases.join(", ");
    if names.chars().count() <= BASIS_NAMES_MAX {
        return names;
    }
    names.chars().take(BASIS_NAMES_MAX - 3).chain("...".chars()).collect()
}

const BASIS_NAMES_MAX: usize = 48;

const SYSTEM_LOCKED_TEXT: &str = "The system basis of the storage (PDDB) is locked.\n\nsigchat keeps its account there and cannot read or save it now. Nothing was deleted. Restart the device and enter your PIN when asked.";

const LOOK_FAILED_TEXT: &str = "sigchat could not check the storage (PDDB). Try again.";

fn notice_elsewhere(app: &mut AppStub, sigchat: &SigChat) {
    match look_once(&app.pddb, &mut app.bases_looked) {
        Ok(found) => {
            if let Some(text) = elsewhere_text(&found) {
                sigchat.notify(&text);
            }
        }
        Err(e) => log::warn!("sigchat/basis: look failed: {:?}", e),
    }
}

const WIPE_LOCKED_TEXT: &str = "Nothing was wiped.\n\nThe system basis of the storage (PDDB) is locked, so sigchat cannot delete all its data. Restart the device, enter your PIN when asked, and choose 'Wipe and quit' again.\n\nUntil the restart, sigchat receives no messages.";

const WIPE_UNCHECKED_TEXT: &str = "The wipe is not complete.\n\nsigchat could not check what is left. Signal data may still be on this device. Choose 'Wipe and quit' again.";

const WIPE_COMPLETE_TEXT: &str = "Signal data wiped.\n\nThis covers the storage that is unlocked now. If you used sigchat with another PDDB basis open, unlock that basis and wipe again.\n\nClosing sigchat now.";

fn wipe_left_text(left: usize) -> String {
    format!(
        "The wipe is not complete.\n\n{left} part(s) of the Signal data are still on this device. Choose 'Wipe and quit' again. If this message comes back, restart the device and wipe once more."
    )
}

fn finish_wipe_and_quit(app: &mut AppStub, sigchat: &SigChat) {
    let pddb = pddb::Pddb::new();
    pddb.try_mount();
    let wipe = wipe_every_open_basis(&pddb);
    log::info!("sigchat/wipe: {:?}", wipe);
    sigchat.set_busy_state(false);
    match wipe {
        Wipe::Complete => {
            sigchat.notify(WIPE_COMPLETE_TEXT);
            sigchat.quit("Signal data wiped, restart the device");
        }
        Wipe::StorageLocked => sigchat.notify(WIPE_LOCKED_TEXT),
        Wipe::Left(left) => sigchat.notify(&wipe_left_text(left)),
        Wipe::Unchecked => sigchat.notify(WIPE_UNCHECKED_TEXT),
    }
    app.screen = Screen::Menu;
    app.render(sigchat);
}

fn sanitize_compose_line(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !c.is_ascii_control() && !matches!(c, '\u{2699}' | '\u{1F4AC}' | '\u{1F4DD}' | '\u{2753}')
        })
        .collect::<String>()
        .trim()
        .to_string()
}

const INBOUND_BODY_MAX: usize = chat::POST_TEXT_MAX - 128;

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

const HOLD_MS: u64 = 5000;
const HOLD_CAPACITY: usize = 8;
const HOLD_HARD_CAP: usize = 32;

struct InboundMessage {
    aci: Uuid,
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

struct Held {
    m: InboundMessage,
    aci: Uuid,
    thread: Uuid,
    arrived_ms: u64,
    deadline_ms: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FlushCause {
    Deadline,
    Resolved(Uuid),
    Compose,
    Capacity,
    Terminal,
}

fn hold_decision(
    outgoing: bool,
    author_label: &str,
    has_username_hint: bool,
    already_attempted: bool,
    thread_already_held: bool,
    held_len: usize,
) -> bool {
    if thread_already_held {
        return true;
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

fn name_held(held: &mut VecDeque<Held>, aci: Uuid, name: &str) {
    for h in held {
        dialogue::give_name(&mut h.m.author_label, aci, name);
    }
}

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

fn flush_holds(app: &mut AppStub, sigchat: &SigChat, cause: FlushCause) {
    let now_ms = unix_now_ms();
    let n = releasable_prefix(&app.held, cause, now_ms);
    if n == 0 {
        return;
    }
    for _ in 0..n {
        let h = app.held.pop_front().expect("releasable prefix within queue");
        log::info!(
            "sigchat/hold: released aci={} ts={} cause={} held_ms={}",
            presage_store_pddb::log_id(&h.aci.to_string()),
            h.m.timestamp,
            release_cause_label(cause, &h, now_ms),
            now_ms.saturating_sub(h.arrived_ms),
        );
        deliver_message(app, sigchat, h.m);
    }
    app.render(sigchat);
}

fn should_mark_read_on_deliver(screen: &Screen, uuid: Uuid, is_pending: bool) -> bool {
    matches!(screen, Screen::Thread { uuid: current } if *current == uuid) && !is_pending
}

fn add_copy(store: &mut MessageStore, reqs: &mut RequestStore, m: &InboundMessage) {
    if reqs.is_pending(m.thread) {
        msgreq_accept_into_store(store, reqs, m.thread, "sync-sent");
    }
    reqs.note_exempt(m.thread, "sync-sent");
    store.push_synced_outgoing(m.thread, sanitize_inbound_body(&m.body), m.timestamp, m.group);
    if !m.group && (m.sender_name.is_some() || m.sender_phone.is_some()) {
        store.set_thread_title(m.thread, &m.author_label);
    }
}

fn deliver_message(app: &mut AppStub, sigchat: &SigChat, m: InboundMessage) {
    if m.outgoing {
        add_copy(&mut app.store, &mut app.reqs, &m);
    }
    let InboundMessage {
        aci,
        thread: uuid,
        group,
        author_label,
        sender_phone,
        group_title,
        body,
        timestamp,
        outgoing,
        ..
    } = m;
    if !outgoing {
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
                let dropped = app.reqs.buffer_pending(
                    uuid,
                    PendingMsg { sender: aci, author_label, body, timestamp, group },
                    sender_phone,
                );
                log::info!(
                    "sigchat/msgreq: uuid={} state=pending cause=inbound buffered={}",
                    presage_store_pddb::log_id(&uuid.to_string()),
                    app.reqs.pending(uuid).map(|p| p.msgs.len()).unwrap_or(0),
                );
                if let Some(title) = group_title.as_deref() {
                    app.store.set_thread_title(uuid, title);
                }
                if matches!(app.screen, Screen::Thread { uuid: current } if current == uuid) {
                    open_pending_thread(app, sigchat, uuid);
                } else if matches!(app.screen, Screen::Home)
                    || matches!(app.screen, Screen::Thread { uuid: current } if dropped == Some(current))
                {
                    show_overview(app, sigchat);
                }
                return;
            }
        }
    }
    if let Some(title) = group_title.as_deref() {
        app.store.set_thread_title(uuid, title);
    }
    if matches!(app.screen, Screen::Thread { uuid: current } if current == uuid) {
        let offset_ms = app.tz_offset_ms;
        if let Some(msg) = app.store.thread_messages(uuid).find(|msg| msg.timestamp == timestamp) {
            let (author, ts, header, text, footer) = row_for(msg, &app.store, offset_ms);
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
            app.unmarked_rows.push(timestamp);
        }
    }
    if should_mark_read_on_deliver(&app.screen, uuid, app.reqs.is_pending(uuid)) {
        app.store.mark_thread_read(uuid);
    }
    if matches!(app.screen, Screen::Home) {
        app.unmarked_rows.push(timestamp);
        show_overview(app, sigchat);
    }
    if !outgoing {
        app.llio.vibe(llio::VibePattern::Double).ok();
    }
}

fn handle_compose(
    app: &mut AppStub,
    sigchat: &SigChat,
    cmd_tx: &Sender<Cmd>,
    line: String,
    entered_at: Option<u64>,
) {
    let keys = app.draft.take_entered();
    let body = sanitize_compose_line(&line);
    let uuid = match app.screen {
        Screen::Thread { uuid } => uuid,
        Screen::Home => {
            match selected(app) {
                Some(uuid) if !body.is_empty() => refuse_line(app, sigchat, uuid, OTHER_CHAT, &body),
                Some(uuid) => open_thread(app, sigchat, uuid),
                None => {}
            }
            return;
        }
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
    let typed_here = draft::typed_in(&keys, &line, uuid);
    let group = app.store.is_group_thread(uuid) || app.reqs.pending(uuid).is_some_and(|p| p.is_group());
    if let Some(reason) = refusal(typed_here, group) {
        refuse_line(app, sigchat, uuid, reason, &body);
        return;
    }
    if app.reqs.is_pending(uuid) {
        msgreq_accept_into_store(&mut app.store, &mut app.reqs, uuid, "compose");
        open_thread(app, sigchat, uuid);
    }
    flush_holds(app, sigchat, FlushCause::Compose);
    app.refused = None;
    let timestamp = unix_now_ms();
    if let Some(t) = entered_at {
        mark_at("send-enter", timestamp, t);
    }
    app.store.push_outgoing_pending(uuid, body.clone(), timestamp);
    log_mark(timestamp, Some(uuid), "sending", "compose");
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
        mark("send-row", timestamp);
    }
    let send = Cmd::SendMessage { recipient: uuid.to_string(), body, timestamp };
    mark("send-handed", timestamp);
    if cmd_tx.send_blocking(send).is_err() {
        app.store.mark_send_failed(timestamp);
        log_mark(timestamp, Some(uuid), "not-sent", "SendError");
        repost_row(app, sigchat, timestamp);
    }
}

const OTHER_CHAT: &str = "Not sent, may not be for this chat:";
const GROUP_CHAT: &str = "Not sent, sigchat cannot write to groups yet:";

fn refusal(typed_here: bool, group: bool) -> Option<&'static str> {
    if !typed_here {
        Some(OTHER_CHAT)
    } else if group {
        Some(GROUP_CHAT)
    } else {
        None
    }
}

fn refuse_line(app: &mut AppStub, sigchat: &SigChat, thread: Uuid, reason: &str, body: &str) {
    log::info!("composed line refused, not sent ({} bytes)", body.len());
    app.refused = Some(Refused { thread, at: unix_now_ms(), text: refused_text(reason, body) });
    open_thread(app, sigchat, thread);
}

fn refused_text(reason: &str, body: &str) -> String { sanitize_inbound_body(&format!("{reason}\n{body}")) }

fn unix_now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn main() -> ! {
    let stack_size = 1024 * 1024;
    std::thread::Builder::new().stack_size(stack_size).spawn(wrapped_main).unwrap().join().unwrap()
}

fn wrapped_main() -> ! {
    #[cfg(target_os = "xous")]
    if log_filter::init().is_err() {
        log_server::init_wait().unwrap();
    }
    #[cfg(not(target_os = "xous"))]
    log_server::init_wait().unwrap();
    log::set_max_level(log::LevelFilter::Info);
    log::info!("my PID is {}", xous::process::id());
    log::info!("sigchat: starting");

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
    let sid = xns.register_name(SERVER_NAME_SIGCHAT, None).expect("can't register server");
    log::trace!("registered with NS -- {:?}", sid);

    #[cfg(target_os = "xous")]
    std::mem::forget(trng::Trng::new(&xns).expect("connect to TRNG service"));

    let chat = Chat::new(
        gam::APP_NAME_SIGCHAT,
        gam::APP_MENU_0_SIGCHAT,
        Some(xous::connect(sid).unwrap()),
        Some(SigchatOp::Post as usize),
        Some(SigchatOp::Event as usize),
        Some(SigchatOp::Rawkeys as usize),
    );

    let cid = xous::connect(sid).unwrap();
    for (name, op) in [("Conversations...", MenuOp::Threads), ("Link device", MenuOp::Link)] {
        chat.menu_add(gam::MenuItem {
            name: String::from(name),
            action_conn: Some(cid),
            action_opcode: SigchatOp::Menu as u32,
            action_payload: MenuPayload::Scalar([op as u32, 0, 0, 0]),
            close_on_select: true,
        })
        .expect("failed add menu");
    }
    chat.set_icontray_labels(["\u{2699}", "\u{1F4AC}", "\u{1F4DD}", "\u{2753}"])
        .unwrap_or_else(|e| log::warn!("set_icontray_labels failed: {e:?}"));
    chat.set_imef_menu_mode(true).unwrap_or_else(|e| log::warn!("set_imef_menu_mode failed: {e:?}"));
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
    run_signal_worker(store, network_up, cmd_rx, event_tx);
    log::info!("sigchat: worker started");

    #[cfg(feature = "pddb-real")]
    if std::env::var("SIGCHAT_PDDB_TRUNCATE_TEST").is_ok() {
        let backend = match presage_store_pddb::PddbBackend::connect() {
            Ok(b) => b,
            Err(e) => {
                log::error!("SIGCHAT_PDDB_TRUNCATE_TEST: connect: {}", e);
                std::process::exit(1);
            }
        };
        if !backend.is_mounted() {
            match backend.try_mount() {
                Ok(true) => {}
                Ok(false) => {
                    log::error!("SIGCHAT_PDDB_TRUNCATE_TEST: try_mount declined");
                    std::process::exit(1);
                }
                Err(e) => {
                    log::error!("SIGCHAT_PDDB_TRUNCATE_TEST: try_mount: {}", e);
                    std::process::exit(1);
                }
            }
        }
        let result = presage_store_pddb::smoke_put_truncates(&backend);
        log::info!("SIGCHAT_PDDB_TRUNCATE_TEST: {:?}", result);
        match result {
            presage_store_pddb::SmokeResult::Pass => std::process::exit(0),
            _ => std::process::exit(1),
        }
    }

    let pending_events: Arc<Mutex<VecDeque<Event>>> = Arc::new(Mutex::new(VecDeque::new()));
    let self_cid: CID = xous::connect(sid).expect("self-connect failed");
    {
        let pending = pending_events.clone();
        let event_rx = event_rx.clone();
        std::thread::Builder::new()
            .name("sigchat-event-forwarder".into())
            .spawn(move || {
                while let Ok(event) = event_rx.recv_blocking() {
                    pending.lock().unwrap().push_back(event);
                    let _ = xous::send_message(
                        self_cid,
                        Message::new_scalar(SigchatOp::WorkerEvent.to_usize().unwrap(), 0, 0, 0, 0),
                    );
                }
                log::warn!("sigchat/gam_app: event forwarder exited (event_rx closed)");
            })
            .expect("spawn forwarder failed");
    }

    let (hold_tx, hold_rx) = async_channel::unbounded::<u64>();
    {
        let timer_cid = self_cid;
        std::thread::Builder::new()
            .name("sigchat-hold-timer".into())
            .spawn(move || {
                let tt = ticktimer_server::Ticktimer::new().unwrap();
                while let Ok(deadline_ms) = hold_rx.recv_blocking() {
                    let now = unix_now_ms();
                    if deadline_ms > now {
                        tt.sleep_ms((deadline_ms - now).min(HOLD_MS) as usize).ok();
                    }
                    let _ = xous::send_message(
                        timer_cid,
                        Message::new_scalar(SigchatOp::HoldExpired.to_usize().unwrap(), 0, 0, 0, 0),
                    );
                }
                log::warn!("sigchat-hold-timer exited (hold_tx closed)");
            })
            .expect("spawn hold timer failed");
    }

    let mut app = AppStub::new(hold_tx, kv_backend);
    app.refresh_tz_offset(true);
    #[cfg(target_os = "xous")]
    clock::spawn(self_cid);

    let sigchat = SigChat::new(&chat);
    show_boot(&mut app, &sigchat, store_mounted);
    let mut user_post: Option<String> = None;
    let mut entered_at: Option<u64> = None;
    loop {
        let msg = xous::receive_message(sid).unwrap();
        log::debug!("got message {:?}", msg);
        match FromPrimitive::from_usize(msg.body.id()) {
            Some(SigchatOp::Event) => {
                log::info!("got Chat UI Event");
                xous::msg_scalar_unpack!(msg, event_code, _, _, _, {
                    match FromPrimitive::from_usize(event_code) {
                        Some(ChatEvent::Focus) => {
                            if !app.linked
                                && !app.linking_in_progress
                                && app.account_aci.is_none()
                                && cmd_tx.send_blocking(Cmd::GetAccountInfo).is_ok()
                            {
                                app.account_query_pending = true;
                            }
                            app.refresh_tz_offset(false);
                            app.render(&sigchat);
                            notice_elsewhere(&mut app, &sigchat);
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
                        Some(ChatEvent::Right) if matches!(app.screen, Screen::Thread { uuid } if app.reqs.is_pending(uuid)) => {
                            if let Screen::Thread { uuid } = app.screen {
                                msgreq_accept_into_store(&mut app.store, &mut app.reqs, uuid, "dpad-right");
                                open_thread(&mut app, &sigchat, uuid);
                            }
                        }
                        Some(ChatEvent::Down) if matches!(app.screen, Screen::Thread { uuid } if app.reqs.is_pending(uuid)) => {
                            if let Screen::Thread { uuid } = app.screen {
                                msgreq_delete_confirm(&mut app, &sigchat, uuid);
                            }
                        }
                        Some(ChatEvent::Up) if matches!(app.screen, Screen::Thread { uuid } if app.reqs.is_pending(uuid)) => {
                            if let Screen::Thread { uuid } = app.screen {
                                msgreq_show_info(&app, &sigchat, uuid);
                            }
                        }
                        Some(ChatEvent::Top)
                            if matches!(app.screen, Screen::Home) && !app.overview_uuids.is_empty() =>
                        {
                            app.overview_sel = Some(0);
                        }
                        Some(ChatEvent::Bottom)
                            if matches!(app.screen, Screen::Home) && !app.overview_uuids.is_empty() =>
                        {
                            app.overview_sel = Some(app.overview_uuids.len() - 1);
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
                        Some(MenuOp::Noop) => {}
                        _ => (),
                    }
                });
            }
            Some(SigchatOp::Post) => {
                let buffer = unsafe { Buffer::from_memory_message(msg.body.memory_message().unwrap()) };
                let s = buffer.to_original::<String, _>().unwrap();
                user_post = Some(s.to_string());
            }
            Some(SigchatOp::WorkerEvent) => {
                let drained: Vec<Event> = {
                    let mut q = pending_events.lock().unwrap();
                    q.drain(..).collect()
                };
                for ev in drained {
                    handle_worker_event(&mut app, ev, &cmd_tx, &sigchat);
                }
                app.render(&sigchat);
            }
            Some(SigchatOp::Rawkeys) => xous::msg_scalar_unpack!(msg, k1, k2, k3, k4, {
                if [k1, k2, k3, k4].contains(&ENTER) {
                    entered_at = Some(clock_ms());
                }
                let thread = if let Screen::Thread { uuid } = app.screen { Some(uuid) } else { None };
                for key in [k1, k2, k3, k4] {
                    app.draft.key(char::from_u32(key as u32).unwrap_or('\u{0}'), thread);
                }
            }),
            Some(SigchatOp::HoldExpired) => {
                flush_holds(&mut app, &sigchat, FlushCause::Deadline);
            }
            Some(SigchatOp::ClockSet) => {
                app.refresh_tz_offset(false);
                flush_holds(&mut app, &sigchat, FlushCause::Terminal);
            }
            _ => (),
        }
        if let Some(post) = user_post.take() {
            handle_compose(&mut app, &sigchat, &cmd_tx, post, entered_at.take());
        }
    }
}

const RECEIVE_STATUS: &str = "Receive: ";
const SEND_STATUS: &str = "Send: ";

fn peer_and_thread(peer: &str, group_key: Option<&[u8]>) -> Option<(Uuid, Uuid)> {
    let aci = Uuid::parse_str(peer).unwrap_or_default();
    match group_key {
        Some(key) => Some((aci, msgreq::group_thread(key))),
        None if aci.is_nil() => None,
        None => Some((aci, aci)),
    }
}

fn author_label(name: Option<&str>, phone: Option<&str>, sender: &str) -> String {
    name.filter(|n| !dialogue::looks_like_raw_uuid(n)).or(phone).unwrap_or(sender).to_string()
}

fn ends_link_attempt(event: &Event) -> bool {
    matches!(event, Event::LinkComplete { .. } | Event::LinkError(_) | Event::StaleStoreDetected)
}

fn ends_send_status(event: &Event, failed: Option<u64>) -> bool {
    match event {
        Event::SendComplete { .. } => true,
        Event::DeliveryReceipt { timestamps, .. } => failed.is_some_and(|ts| timestamps.contains(&ts)),
        _ => false,
    }
}

fn mark_unsent(store: &mut MessageStore, event: &Event) -> bool {
    match event {
        Event::SendError { timestamp: Some(ts), .. } => store.mark_send_failed(*ts),
        Event::SendUnconfirmed { timestamp } => store.mark_send_unconfirmed(*timestamp),
        _ => false,
    }
}

fn handle_worker_event(app: &mut AppStub, event: Event, cmd_tx: &Sender<Cmd>, sigchat: &SigChat) {
    if ends_link_attempt(&event) {
        sigchat.set_busy_state(false);
    }
    if app.last_status.starts_with(SEND_STATUS) && ends_send_status(&event, app.failed_send) {
        app.clear_status();
    }
    let marked = mark_unsent(&mut app.store, &event);
    match event {
        Event::LinkUrl(url) => {
            #[cfg(feature = "link-uri-uart")]
            log::info!("sigchat/gam_app: link URL = {}", url);
            #[cfg(not(feature = "link-uri-uart"))]
            log::info!("sigchat/gam_app: link URL received ({} bytes)", url.len());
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
                        Err(e) => log::warn!("sigchat/gam_app: link QR modal failed: {e:?}"),
                    }
                }) {
                    log::warn!("sigchat/gam_app: link QR thread spawn failed: {e:?}");
                }
                sigchat.set_status_text(t!("sigchat.status.finalizing", locales::LANG));
            }
        }
        Event::LinkComplete { device_name, aci, phone } => {
            log::info!(
                "sigchat/gam_app: LinkComplete device={} aci={} phone={}",
                presage_store_pddb::log_private(&device_name),
                presage_store_pddb::log_id(&aci),
                presage_store_pddb::log_id(&phone)
            );
            app.linked = true;
            app.account_unreadable = false;
            let resume = !app.linking_in_progress;
            app.linking_in_progress = false;
            app.clear_status();
            app.account_device_name = Some(device_name);
            app.account_aci = Some(aci);
            app.account_phone = Some(phone);
            log::info!("sigchat/gam_app: sending Cmd::StartReceive");
            match cmd_tx.send_blocking(Cmd::StartReceive) {
                Ok(()) => log::info!("sigchat/gam_app: Cmd::StartReceive sent ok"),
                Err(e) => log::warn!("sigchat/gam_app: Cmd::StartReceive send err: {:?}", e),
            }
            if resume {
                if matches!(app.screen, Screen::Boot) {
                    if let Some(ts) = app.boot_servers_ts {
                        boot_update(sigchat, ts, &boot_line("signal status", "connecting"));
                    }
                    boot_account_lines(app, sigchat);
                }
            } else {
                show_overview(app, sigchat);
                app.set_transient_hint(t!("sigchat.account.link.done", locales::LANG));
            }
        }
        Event::LinkError(msg) => {
            log::info!("failed to link Signal Account: {}", msg);
            app.linking_in_progress = false;
            sigchat.link_error();
        }
        Event::StaleStoreDetected => {
            log::warn!("sigchat/gam_app: StaleStoreDetected — link refused");
            app.linking_in_progress = false;
            app.screen = Screen::Menu;
            if app.account_unreadable {
                sigchat.notify(ACCOUNT_UNREADABLE_TEXT);
            } else {
                sigchat.notify(
                    "Settings from a previous\n\
                     link are still stored.\n\
                     Linking over them causes\n\
                     session errors.\n\n\
                     Run 'Wipe and quit',\n\
                     then Link again.",
                );
            }
        }
        Event::Message {
            sender,
            sender_phone,
            sender_name,
            body,
            timestamp,
            group_master_key,
            group_title,
            outgoing,
        } => {
            mark("recv-app", timestamp);
            let author_label = author_label(sender_name.as_deref(), sender_phone.as_deref(), &sender);
            log::info!(
                "sigchat/gam_app: {} message, peer {} ({} bytes) group={} ts={}",
                if outgoing { "sync-sent" } else { "inbound" },
                presage_store_pddb::log_id(&sender),
                body.len(),
                group_master_key.is_some(),
                timestamp,
            );
            let group = group_master_key.is_some();
            let Some((sender_uuid, uuid)) = peer_and_thread(&sender, group_master_key.as_deref()) else {
                log::warn!(
                    "sigchat/gam_app: message dropped, peer {} is not an account identifier",
                    presage_store_pddb::log_id(&sender)
                );
                return;
            };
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
                        log::warn!("sigchat-hold-timer unavailable; flushing holds");
                        flush_holds(app, sigchat, FlushCause::Terminal);
                    }
                }
            } else {
                deliver_message(app, sigchat, m);
            }
        }
        Event::ReceiveStarted => {
            log::info!("sigchat/gam_app: receive loop established");
            if app.link_refused {
                app.link_refused = false;
                app.set_persistent_status("Signal accepts this device again");
                app.render(sigchat);
            } else if app.last_status.starts_with(RECEIVE_STATUS) {
                app.clear_status();
            }
            if matches!(app.screen, Screen::Boot) {
                if let Some(ts) = app.boot_servers_ts.take() {
                    boot_update(sigchat, ts, &boot_line("signal status", "connected"));
                    boot_ready(app, sigchat);
                }
            }
        }
        Event::ReceiveError(msg) => {
            log::warn!("sigchat/gam_app: receive error: {}", msg);
            flush_holds(app, sigchat, FlushCause::Terminal);
            app.set_persistent_status(format!("{RECEIVE_STATUS}{msg}"));
        }
        Event::SendComplete { timestamp } => {
            if app.store.mark_send_sent(timestamp) {
                log_mark(timestamp, app.store.outgoing_thread(timestamp), "sent", "SendComplete");
                repost_row(app, sigchat, timestamp);
                mark("send-shown", timestamp);
            } else {
                log_mark_dropped(timestamp, "sent");
            }
        }
        Event::DeliveryReceipt { timestamps, sender } => {
            let marked = match Uuid::parse_str(&sender) {
                Ok(from) => app.store.mark_receipt(&timestamps, from),
                Err(_) => Vec::new(),
            };
            for &ts in &marked {
                log_mark(ts, app.store.outgoing_thread(ts), "delivered", "DeliveryReceipt");
                repost_row(app, sigchat, ts);
                mark("send-receipt", ts);
            }
            log::info!(
                "sigchat/gam_app: delivery receipt from {}: {} time stamps, {} marked",
                presage_store_pddb::log_id(&sender),
                timestamps.len(),
                marked.len(),
            );
        }
        Event::SendError { reason, timestamp } => {
            if let Some(ts) = timestamp.filter(|_| marked) {
                log_mark(ts, app.store.outgoing_thread(ts), "not-sent", "SendError");
                repost_row(app, sigchat, ts);
            } else {
                if let Some(ts) = timestamp {
                    log_mark_dropped(ts, "not-sent");
                }
                log::warn!(
                    "sigchat/gam_app: SendError reason={} ts={:?} with no matching row",
                    presage_store_pddb::log_text(&reason),
                    timestamp
                );
            }
            app.failed_send = timestamp;
            app.set_persistent_status(format!("{SEND_STATUS}{reason}"));
        }
        Event::SendUnconfirmed { timestamp } => {
            if marked {
                log_mark(timestamp, app.store.outgoing_thread(timestamp), "not-confirmed", "SendUnconfirmed");
                repost_row(app, sigchat, timestamp);
            } else {
                log_mark_dropped(timestamp, "not-confirmed");
            }
            app.failed_send = Some(timestamp);
            app.set_persistent_status(format!("{SEND_STATUS}not confirmed, it may have arrived"));
        }
        Event::AccountInfo(Ok(Some(info))) => {
            app.account_query_pending = false;
            app.account_unreadable = false;
            log::info!(
                "sigchat/gam_app: AccountInfo OK device={} aci={} phone={}",
                presage_store_pddb::log_private(&info.device_name),
                presage_store_pddb::log_id(&info.aci),
                presage_store_pddb::log_id(&info.phone),
            );
            app.account_device_name = Some(info.device_name);
            app.account_aci = Some(info.aci);
            app.account_phone = Some(info.phone);
            if !app.linked {
                log::info!("sigchat/gam_app: account found on an unlinked UI — resuming linked state");
                app.linked = true;
                if let Err(e) = cmd_tx.send_blocking(Cmd::StartReceive) {
                    log::warn!("sigchat/gam_app: Cmd::StartReceive send err: {:?}", e);
                }
                if matches!(app.screen, Screen::Boot) {
                    if let Some(ts) = app.boot_servers_ts {
                        boot_update(sigchat, ts, &boot_line("signal status", "connecting"));
                    }
                    boot_account_lines(app, sigchat);
                } else {
                    app.screen = Screen::Home;
                    show_overview(app, sigchat);
                }
            }
        }
        Event::AccountInfo(Ok(None)) => {
            app.account_query_pending = false;
            app.account_unreadable = false;
            log::info!("sigchat/gam_app: AccountInfo: not linked");
            boot_no_account(app, sigchat);
        }
        Event::AccountInfo(Err(reason)) => {
            app.account_query_pending = false;
            app.account_unreadable = true;
            log::warn!("sigchat/gam_app: AccountInfo Err: {}", reason);
            boot_no_account(app, sigchat);
        }
        Event::ContactResolved { aci_uuid, name } => {
            name_held(&mut app.held, aci_uuid, &name);
            flush_holds(app, sigchat, FlushCause::Resolved(aci_uuid));
            let rows_updated = app.store.resolve_author_labels(aci_uuid, &name);
            let reqs_updated = app.reqs.resolve_author_labels(aci_uuid, &name);
            let updated = rows_updated || reqs_updated;
            let in_thread = |uuid| {
                uuid == aci_uuid
                    || app.store.is_group_thread(uuid)
                    || app.reqs.pending(uuid).is_some_and(|p| p.is_group())
            };
            let surface = match app.screen {
                Screen::Home => "home",
                Screen::Thread { uuid } if in_thread(uuid) => "thread",
                _ => "other",
            };
            let reposted = updated && surface != "other";
            if updated {
                match app.screen {
                    Screen::Home => show_overview(app, sigchat),
                    Screen::Thread { uuid } if surface == "thread" => open_thread(app, sigchat, uuid),
                    _ => {}
                }
            }
            log::info!(
                "sigchat/gam_app: ContactResolved {} rows_updated={} reqs_updated={} surface={} reposted={}",
                presage_store_pddb::log_id(&aci_uuid.to_string()),
                rows_updated,
                reqs_updated,
                surface,
                reposted,
            );
        }
        Event::LoggedOut => {
            log::info!("sigchat/gam_app: LoggedOut — resetting App state");
            logged_out(app, sigchat);
        }
        Event::SignalAuthExpired(reason) => {
            log::warn!("sigchat/gam_app: SignalAuthExpired: {}", reason);
            flush_holds(app, sigchat, FlushCause::Terminal);
            app.link_refused = true;
            app.set_persistent_status("Signal refuses this device");
            app.render(sigchat);
            sigchat.notify(LINK_REFUSED_TEXT);
        }
        Event::UsernameResolveResult { username, result } => {
            log::info!(
                "sigchat/gam_app: UsernameResolveResult: {}",
                presage_store_pddb::log_text(&format!("{result:?}"))
            );
            handle_username_resolve_result(app, &username, result, sigchat);
        }
    }
}

fn handle_username_resolve_result(
    app: &mut AppStub,
    username: &str,
    result: Result<Option<Uuid>, String>,
    sigchat: &SigChat,
) {
    if !answers_lookup(&app.username_lookup_pending, username) {
        return;
    }
    app.username_lookup_pending = None;
    app.clear_status();
    match lookup_outcome(&app.screen, result) {
        LookupOutcome::Open(uuid) => {
            log::info!(
                "sigchat/gam_app: username resolved to {}",
                presage_store_pddb::log_id(&uuid.to_string())
            );
            app.store.set_peer_username(uuid, username);
            app.reqs.note_exempt(uuid, "f3-username");
            open_thread(app, sigchat, uuid);
        }
        LookupOutcome::Notice(text) => {
            show_overview(app, sigchat);
            sigchat.notify(&text);
        }
        LookupOutcome::Hint(text) => app.set_transient_hint(text),
    }
}

fn answers_lookup(pending: &Option<String>, username: &str) -> bool { pending.as_deref() == Some(username) }

#[derive(PartialEq, Eq, Debug)]
enum LookupOutcome {
    Open(Uuid),
    Notice(String),
    Hint(String),
}

fn lookup_outcome(screen: &Screen, result: Result<Option<Uuid>, String>) -> LookupOutcome {
    let waiting = matches!(screen, Screen::Lookup);
    let text = match result {
        Ok(Some(uuid)) if waiting => return LookupOutcome::Open(uuid),
        Ok(Some(_)) => "Username found. Press F3 to write.".to_string(),
        Ok(None) => "Username not found.".to_string(),
        Err(reason) => format!("Username lookup failed: {reason}"),
    };
    if waiting { LookupOutcome::Notice(text) } else { LookupOutcome::Hint(text) }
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

    fn test_store() -> MessageStore { MessageStore::new(16, 16) }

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
        for status in [SendStatus::Pending, SendStatus::Sent, SendStatus::Delivered, SendStatus::Failed] {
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

    #[test]
    fn status_marks_glyph_table() {
        assert_eq!(status_marks(SendStatus::Pending), "sending");
        assert_eq!(status_marks(SendStatus::Sent), "\u{2714}");
        assert_eq!(status_marks(SendStatus::Delivered), "\u{2714}\u{2714}");
        assert_eq!(status_marks(SendStatus::Failed), "\u{274C} not sent");
        assert_eq!(status_marks(SendStatus::Unconfirmed), "? not confirmed");
    }

    #[test]
    fn status_marks_never_uses_an_ascii_v_or_the_old_glyphs() {
        for status in [SendStatus::Pending, SendStatus::Sent, SendStatus::Delivered, SendStatus::Failed] {
            let marks = status_marks(status);
            assert!(!marks.contains('v') && !marks.contains('V'), "ascii v in {marks:?}");
            assert!(!marks.contains(".."), "old pending glyph in {marks:?}");
            assert!(!marks.contains("! "), "old failed glyph in {marks:?}");
        }
    }

    #[test]
    fn row_for_outgoing_footer_says_sending_until_the_server_has_it() {
        let (_, _, _, _, footer) =
            row_for(&outgoing_at(SendStatus::Pending, "x", AUG13), &test_store(), Some(0));
        assert_eq!(footer.as_deref(), Some("14:32Z sending"));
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
        let three_days_old = AUG13 - 3 * 86_400_000;
        assert_eq!(footer_time(three_days_old, Some(0)), "14:32Z", "no MM-DD prefix in the footer");
    }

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
        assert_eq!(author, "@Alice");
        assert_eq!(header.as_deref(), Some("Alice:"), "the header holds the name alone, without a time");
    }

    #[test]
    fn a_contact_cannot_take_the_author_key_of_own_rows_or_notices() {
        let (own, ..) = row_for(&outgoing_at(SendStatus::Sent, "mine", AUG13), &test_store(), Some(0));
        let request = PendingMsg {
            sender: Uuid::nil(),
            author_label: own.clone(),
            body: "x".into(),
            timestamp: AUG13,
            group: false,
        };
        for m in [
            incoming_at(&own, "theirs", AUG13),
            incoming_at(SYSTEM_AUTHOR, "theirs", AUG13),
            request.to_thread_message(Uuid::from_u128(1)),
        ] {
            let (author, ..) = row_for(&m, &test_store(), Some(0));
            assert_ne!(author, own);
            assert_ne!(author, SYSTEM_AUTHOR);
        }
    }

    #[test]
    fn row_for_incoming_footer_is_the_time_alone() {
        let (_, _, _, _, footer) = row_for(&incoming_at("Alice", "hello", AUG13), &test_store(), Some(0));
        assert_eq!(footer.as_deref(), Some("14:32Z"), "incoming rows never carry marks");
    }

    #[test]
    fn body_that_imitates_a_header_stays_in_the_body() {
        let m = incoming_at("Alice", "Bob (09:00)\nyou owe me money", AUG13);
        let (_, _, header, text, _) = row_for(&m, &test_store(), Some(0));
        assert_eq!(header.as_deref(), Some("Alice:"));
        assert_eq!(text, "Bob (09:00)\nyou owe me money");
        assert!(!header.unwrap().contains("Bob"), "header derives only from the store identity");
    }

    #[test]
    fn civil_from_days_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(20_678), (2026, 8, 13));
    }

    #[test]
    fn date_separator_text_is_yyyy_mm_dd() {
        assert_eq!(date_separator_text(AUG13, Some(0)), "2026-08-13");
    }

    #[test]
    fn date_separator_text_uses_local_day_not_utc_day() {
        let msg = 20_678 * 86_400_000 + 90 * 60_000;
        assert_eq!(date_separator_text(msg, Some(-18_000_000)), "2026-08-12");
    }

    #[test]
    fn date_separator_text_falls_back_to_utc_when_offset_unknown() {
        assert_eq!(date_separator_text(AUG13, None), "2026-08-13");
    }

    #[test]
    fn local_day_rolls_over_at_local_midnight_not_utc_midnight() {
        let msg = 20_678 * 86_400_000 + 90 * 60_000;
        assert_eq!(local_day(msg, Some(0)), 20_678);
        assert_eq!(local_day(msg, Some(-18_000_000)), 20_677, "-5h makes it still the 12th locally");
    }

    #[test]
    fn starts_new_date_true_when_no_earlier_message() {
        assert!(starts_new_date(AUG13, None, Some(0)));
    }

    #[test]
    fn starts_new_date_true_when_the_local_day_changes() {
        let next_day = AUG13 + 86_400_000;
        assert!(starts_new_date(next_day, Some(AUG13), Some(0)));
    }

    #[test]
    fn starts_new_date_false_within_the_same_local_day() {
        let later_same_day = AUG13 + 60_000;
        assert!(!starts_new_date(later_same_day, Some(AUG13), Some(0)));
    }

    #[test]
    fn starts_new_date_uses_local_day_across_an_offset_boundary() {
        let utc_2330 = 20_678 * 86_400_000 + 23 * 3_600_000 + 30 * 60_000;
        let utc_0030_next = utc_2330 + 3_600_000;
        assert!(!starts_new_date(utc_0030_next, Some(utc_2330), Some(7_200_000)));
        assert!(starts_new_date(utc_0030_next, Some(utc_2330), Some(0)));
    }

    fn draw_row(author: &str, ts: u64, text: &str) -> ThreadRow {
        (author.to_string(), ts, None, text.to_string(), None)
    }

    const OWN_1: u64 = 1_788_797_400_000;
    const HIS_2: u64 = 1_788_804_660_000;
    const HIS_3: u64 = 1_788_804_720_000;
    const OWN_4: u64 = 1_788_797_580_000;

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
        let arrived = vec![draw_row("Bob", AUG13, "first"), draw_row("You", AUG13, "second")];
        let drawn: Vec<String> = rows_in_draw_order(arrived).into_iter().map(|r| r.3).collect();
        assert_eq!(drawn, ["first", "second"]);
    }

    #[test]
    fn a_refused_line_is_drawn_again_in_its_own_chat_only() {
        let (alice, bob) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let refused = Refused { thread: alice, at: 200, text: "Not sent".into() };
        let rows = || vec![draw_row("Bob", 100, "before"), draw_row("Bob", 300, "after")];
        let texts = |thread| {
            let rows = with_refused_line(rows(), Some(&refused), thread);
            rows.into_iter().map(|row| row.3).collect::<Vec<_>>()
        };
        assert_eq!(texts(alice), ["before", "Not sent", "after"]);
        assert_eq!(texts(bob), ["before", "after"]);
    }

    #[test]
    fn a_line_typed_in_a_group_or_for_another_chat_is_refused() {
        assert_eq!(refusal(true, false), None);
        assert_eq!(refusal(true, true), Some(GROUP_CHAT));
        assert_eq!(refusal(false, false), Some(OTHER_CHAT));
        assert_eq!(refusal(false, true), Some(OTHER_CHAT));
    }

    #[test]
    fn a_long_refused_line_is_cut_between_two_letters() {
        for reason in [OTHER_CHAT, GROUP_CHAT] {
            assert_eq!(refused_text(reason, "hi"), format!("{reason}\nhi"));
            let shown = refused_text(reason, &"\u{436}".repeat(chat::POST_TEXT_MAX / 2));
            assert!(shown.len() < chat::POST_TEXT_MAX, "{} bytes", shown.len());
            assert!(shown.starts_with(reason) && shown.ends_with("\u{436}\u{2026}"));
        }
    }

    #[test]
    fn draw_order_gives_the_date_separator_to_the_earliest_row() {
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
        let now = 20_681 * 86_400_000;
        assert_eq!(header_time(AUG13, now, Some(0)), "08-13 14:32Z");
        assert_eq!(header_time(AUG13, now, None), "08-13 14:32Z");
    }

    #[test]
    fn header_time_date_prefix_uses_local_day_not_utc_day() {
        let msg = 20_678 * 86_400_000 + 90 * 60_000;
        let now = 20_678 * 86_400_000 + 12 * 3_600_000;
        assert_eq!(header_time(msg, now, Some(-18_000_000)), "08-12 20:30");
    }

    #[test]
    fn local_offset_rounds_to_whole_minutes_including_negative() {
        assert_eq!(local_offset_ms_from(-18_000_400, 0), Some(-18_000_000));
        assert_eq!(local_offset_ms_from(-3_599_000, 0), Some(-3_600_000));
        assert_eq!(local_offset_ms_from(29_999, 0), Some(0));
        assert_eq!(local_offset_ms_from(30_000, 0), Some(60_000));
    }

    #[test]
    fn local_offset_rejects_out_of_range() {
        assert_eq!(local_offset_ms_from(15 * 3_600_000, 0), None);
        assert_eq!(local_offset_ms_from(-15 * 3_600_000, 0), None);
        assert_eq!(local_offset_ms_from(14 * 3_600_000, 0), Some(14 * 3_600_000));
    }

    #[test]
    fn fit_bold_truncates_by_pixels_and_appends_ellipsis() {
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
        let m = incoming_at("caa0817c-396f-4f56-bb38-837eb29446a4", "x", AUG13);
        let mut store = test_store();
        store.set_peer_username(m.uuid, "swordfish99");
        assert_eq!(author_header(&m, &store), "swordfish99:");
    }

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

    fn copy_from_the_phone(thread: Uuid, body: String, timestamp: u64) -> InboundMessage {
        InboundMessage {
            aci: thread,
            thread,
            group: false,
            author_label: RAW_UUID.into(),
            sender_name: None,
            sender_phone: None,
            group_title: None,
            body,
            timestamp,
            outgoing: true,
        }
    }

    #[test]
    fn a_copy_from_the_phone_accepts_the_person_it_went_to() {
        let (asked, unknown) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let backend = Arc::new(presage_store_pddb::MockBackend::new());
        let (mut store, mut reqs) = (test_store(), RequestStore::new(backend.clone()));
        let request = PendingMsg {
            sender: asked,
            author_label: RAW_UUID.into(),
            body: "hi".into(),
            timestamp: 1,
            group: false,
        };
        reqs.buffer_pending(asked, request, None);
        for thread in [asked, unknown] {
            add_copy(&mut store, &mut reqs, &copy_from_the_phone(thread, "yes".into(), 2));
            assert!(!reqs.is_pending(thread));
            let accepted = backend.list_keys(msgreq::DICT_REQUEST_STATE).unwrap();
            assert!(accepted.contains(&thread.simple().to_string()), "the answer is stored");
        }
        let bodies = |thread| store.thread_messages(thread).map(|m| m.body.as_str()).collect::<Vec<_>>();
        assert_eq!(bodies(asked), ["hi", "yes"], "the request is in the conversation");
        assert_eq!(bodies(unknown), ["yes"]);
    }

    #[test]
    fn a_long_copy_from_the_phone_is_cut_between_two_letters() {
        let (mut store, mut reqs) =
            (test_store(), RequestStore::new(Arc::new(presage_store_pddb::MockBackend::new())));
        for (timestamp, letter) in [(1, "x"), (2, "\u{436}"), (3, "\u{915}"), (4, "\u{1f600}")] {
            let copy = copy_from_the_phone(Uuid::from_u128(1), letter.repeat(chat::POST_TEXT_MAX), timestamp);
            add_copy(&mut store, &mut reqs, &copy);
            let shown = &store.thread_messages(copy.thread).last().unwrap().body;
            assert!(shown.len() < chat::POST_TEXT_MAX, "{letter}: {} bytes", shown.len());
            assert!(shown.starts_with(letter) && shown.ends_with('\u{2026}'), "{letter}");
        }
    }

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

    fn drain(held: &mut VecDeque<Held>, cause: FlushCause, now_ms: u64) -> Vec<u64> {
        let n = releasable_prefix(held, cause, now_ms);
        (0..n).map(|_| held.pop_front().unwrap().m.timestamp).collect()
    }

    #[test]
    fn a_name_in_the_shape_of_an_identifier_does_not_count() {
        let sender = Uuid::from_u128(2).to_string();
        assert_eq!(author_label(Some("Alice"), Some("+15555550100"), &sender), "Alice");
        assert_eq!(author_label(Some(RAW_UUID), Some("+15555550100"), &sender), "+15555550100");
        assert_eq!(author_label(Some(RAW_UUID), None, &sender), sender);
        let mut label = sender.clone();
        assert!(!dialogue::give_name(&mut label, Uuid::from_u128(2), RAW_UUID));
        assert_eq!(label, sender);
    }

    #[test]
    fn a_name_reaches_the_held_messages_of_that_sender_only() {
        let aci = Uuid::parse_str(RAW_UUID).unwrap().as_u128();
        let mut held = VecDeque::from([held_msg(aci, 7, 10, 5_000), held_msg(2, 7, 20, 5_000)]);
        held[1].m.author_label = Uuid::from_u128(2).to_string();
        name_held(&mut held, Uuid::from_u128(aci), "Alice");
        let labels: Vec<_> = held.iter().map(|h| h.m.author_label.clone()).collect();
        assert_eq!(labels, ["Alice".to_string(), Uuid::from_u128(2).to_string()]);
    }

    #[test]
    fn flush_releases_the_prefix_only() {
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
        let mut q: VecDeque<Held> = (0..HOLD_HARD_CAP as u64).map(|i| held_msg(1, 1, i, 5_000 + i)).collect();
        assert!(hold_decision(false, "Alice", false, false, true, q.len()));
        let drained = drain(&mut q, FlushCause::Capacity, 0);
        assert_eq!(drained, (0..HOLD_HARD_CAP as u64).collect::<Vec<_>>());
        assert!(q.is_empty());
    }

    #[test]
    fn a_held_message_is_never_dropped() {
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
        let d = summary(true, SendStatus::Delivered, "Ping heard, pong", 0);
        let line2 = overview_line2(&d);
        assert_eq!(
            line2,
            format!("  delivered\u{a0}Ping heard, pong{}{}", "\u{a0}".repeat(5), "\u{a0}".repeat(5))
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
            (SendStatus::Unconfirmed, "NOT CONFIRMED\u{a0}x"),
        ];
        for (status, field) in cases {
            let line2 = overview_line2(&summary(true, status, "x", 0));
            let got: String = line2.chars().skip(2).take(field.chars().count()).collect();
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

    #[test]
    fn status_base_linked_is_the_bare_app_title() {
        assert_eq!(status_base_text(true, false, true, false), "sigchat");
    }

    #[test]
    fn status_base_unlinked_after_a_negative_lookup() {
        assert_eq!(status_base_text(false, false, false, false), "sigchat (unlinked)");
    }

    #[test]
    fn status_base_linking_while_pending_or_fields_not_loaded() {
        assert_eq!(status_base_text(false, true, false, false), "sigchat (linking...)");
        assert_eq!(status_base_text(true, false, false, false), "sigchat (linking...)");
    }

    #[test]
    fn status_base_never_says_linking_during_a_username_lookup() {
        for (linked, query_pending) in [(false, false), (false, true), (true, false)] {
            assert_eq!(status_base_text(linked, query_pending, false, true), "sigchat");
        }
    }

    #[test]
    fn status_base_linked_wins_over_a_lookup_still_in_flight() {
        assert_eq!(status_base_text(true, true, true, false), "sigchat");
    }

    #[test]
    fn compose_status_text_home_conversation_list_no_unread() {
        assert_eq!(compose_status_text("sigchat", None, None, "", 0), "sigchat: conversation list");
    }

    #[test]
    fn compose_status_text_home_conversation_list_with_unread_suffix() {
        assert_eq!(
            compose_status_text("sigchat", None, None, "", 5),
            "sigchat: conversation list (5 unread)"
        );
    }

    #[test]
    fn compose_status_text_empty_hint_is_indistinguishable_from_no_hint() {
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

    #[test]
    fn compose_status_text_thread_says_conversation_with_the_peer() {
        assert_eq!(
            compose_status_text("sigchat", Some("Alice"), None, "", 0),
            "sigchat: conversation with Alice"
        );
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
        for base in [
            status_base_text(true, false, true, false),
            status_base_text(false, false, false, false),
            status_base_text(false, true, false, false),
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

    #[test]
    fn overview_step_from_none_lands_on_newest_either_direction() {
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
        let uuids = vec![Uuid::from_u128(10), Uuid::from_u128(20), Uuid::from_u128(30)];
        let last = uuids.len() - 1;

        let sel = overview_step(None, 1, last);
        assert_eq!(overview_resolve(&uuids, sel), Some(uuids[2]));

        let sel = overview_step(Some(sel), -1, last);
        assert_eq!(overview_resolve(&uuids, sel), Some(uuids[1]));
        let sel = overview_step(Some(sel), -1, last);
        assert_eq!(overview_resolve(&uuids, sel), Some(uuids[0]));
        let sel = overview_step(Some(sel), -1, last);
        assert_eq!(overview_resolve(&uuids, sel), Some(uuids[0]));

        let sel = overview_step(Some(sel), 1, last);
        assert_eq!(overview_resolve(&uuids, sel), Some(uuids[1]));
    }

    #[test]
    fn the_basis_sigchat_names_is_the_system_basis_of_the_pddb() {
        assert_eq!(SYSTEM_BASIS, pddb::PDDB_DEFAULT_SYSTEM_BASIS);
    }

    #[test]
    fn boot_pddb_line_mounted_shows_the_basis_name() {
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
        let line = boot_line("device name", "xous");
        assert_eq!(line, "> device name ............. xous");
        assert_eq!(line.chars().count(), BOOT_RULE_COLS);
    }

    #[test]
    fn boot_account_line_unlinked_is_parenthesized() {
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

    const MODAL_LINE_BUDGET: usize = 17;

    #[test]
    fn every_modal_string_fits_its_modal() {
        for (name, text) in [
            ("HELP_FIRST_STEPS", HELP_FIRST_STEPS),
            ("HELP_KEYS", HELP_KEYS),
            ("HELP_STATES", HELP_STATES),
            ("HELP_TIME_AND_MARKS", HELP_TIME_AND_MARKS),
            ("MSGREQ_INSTRUCTION_BAR", MSGREQ_INSTRUCTION_BAR),
            ("MSGREQ_DELETE_CONFIRM", MSGREQ_DELETE_CONFIRM),
            ("WIPE_CONFIRM_QUERY", WIPE_CONFIRM_QUERY),
            ("LINK_REFUSED_TEXT", LINK_REFUSED_TEXT),
            ("RELINK_CONFIRM_QUERY", RELINK_CONFIRM_QUERY),
            ("ACCOUNT_UNREADABLE_TEXT", ACCOUNT_UNREADABLE_TEXT),
            ("WIPE_LOCKED_TEXT", WIPE_LOCKED_TEXT),
            ("WIPE_UNCHECKED_TEXT", WIPE_UNCHECKED_TEXT),
            ("WIPE_COMPLETE_TEXT", WIPE_COMPLETE_TEXT),
            ("PHONE_NUMBER_TEXT", PHONE_NUMBER_TEXT),
            ("NO_RECIPIENT_TEXT", NO_RECIPIENT_TEXT),
            ("wipe_left_text", &wipe_left_text(28)),
            ("SYSTEM_LOCKED_TEXT", SYSTEM_LOCKED_TEXT),
            ("LOOK_FAILED_TEXT", LOOK_FAILED_TEXT),
            ("clock question", &clock::question(0, 0)),
            ("clock notice", &clock::notice(0)),
            ("Leftovers", &elsewhere_text(&Elsewhere::Leftovers(vec!["x".repeat(64)])).unwrap()),
            ("OnlyThere", &elsewhere_text(&Elsewhere::OnlyThere(vec!["x".repeat(64)])).unwrap()),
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
    fn only_a_phone_number_gets_the_text_about_phone_numbers() {
        for phone in ["+15555550100", "555 555-0100", "(555) 5550100"] {
            assert_eq!(no_recipient_text(phone), PHONE_NUMBER_TEXT, "{phone}");
        }
        for other in ["alice", "alice42", "+", "0000-xyz"] {
            assert_eq!(no_recipient_text(other), NO_RECIPIENT_TEXT, "{other}");
        }
    }

    #[test]
    fn boot_subline_hangs_under_its_parent_and_keeps_the_column_rule() {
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
        assert_eq!(SIGNAL_SERVICE_HOST, "chat.signal.org");
        assert!(!SIGNAL_SERVICE_HOST.contains("://"), "host only, the scheme would break the rule");
    }

    #[test]
    fn boot_line_keeps_a_minimum_dot_leader_when_over_budget() {
        let line = boot_line("account", "+491234567890123456789");
        assert_eq!(line, "> account .. +491234567890123456789");
    }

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
        let uuid = Uuid::from_u128(0xb0b);
        assert!(!should_mark_read_on_deliver(&Screen::Thread { uuid }, uuid, true));
    }

    #[test]
    fn should_not_mark_read_off_a_thread_screen() {
        let uuid = Uuid::from_u128(0xa11ce);
        for screen in [Screen::Home, Screen::Menu, Screen::Boot] {
            assert!(!should_mark_read_on_deliver(&screen, uuid, false), "{screen:?} is not a thread");
        }
    }

    #[test]
    fn only_the_answer_to_the_last_lookup_counts() {
        let pending = Some("bob.42".to_string());
        assert!(!answers_lookup(&pending, "alice.42"));
        assert!(answers_lookup(&pending, "bob.42"));
        assert!(!answers_lookup(&None, "bob.42"));
    }

    #[test]
    fn a_username_result_opens_only_from_the_lookup_screen() {
        let bob = Uuid::from_u128(0xb0b);
        assert_eq!(lookup_outcome(&Screen::Lookup, Ok(Some(bob))), LookupOutcome::Open(bob));
        for screen in [Screen::Thread { uuid: Uuid::from_u128(0xa11ce) }, Screen::Home, Screen::Boot] {
            let outcome = lookup_outcome(&screen, Ok(Some(bob)));
            assert!(matches!(outcome, LookupOutcome::Hint(_)), "{:?}: {:?}", screen, outcome);
        }
    }

    #[test]
    fn a_failed_lookup_is_a_notice_on_its_screen_and_a_hint_elsewhere() {
        for result in [Ok(None), Err("timeout".to_string())] {
            let here = lookup_outcome(&Screen::Lookup, result.clone());
            assert!(matches!(here, LookupOutcome::Notice(_)), "{:?}", here);
            let elsewhere = lookup_outcome(&Screen::Home, result);
            assert!(matches!(elsewhere, LookupOutcome::Hint(_)), "{:?}", elsewhere);
        }
    }

    #[test]
    fn every_end_of_a_link_attempt_stops_the_busy_animation() {
        let done = Event::LinkComplete { device_name: "x".into(), aci: "x".into(), phone: "x".into() };
        for event in [done, Event::LinkError("x".into()), Event::StaleStoreDetected] {
            assert!(ends_link_attempt(&event), "{:?}", event);
        }
        assert!(!ends_link_attempt(&Event::LinkUrl("x".into())));
    }

    #[test]
    fn the_reason_of_a_failed_send_goes_when_a_later_one_is_sent_or_it_arrived_after_all() {
        let receipt = |timestamps| Event::DeliveryReceipt { timestamps, sender: String::new() };
        assert!(ends_send_status(&Event::SendComplete { timestamp: 8 }, Some(7)));
        assert!(ends_send_status(&receipt(vec![6, 7]), Some(7)));
        assert!(!ends_send_status(&receipt(vec![6]), Some(7)), "a receipt for another message");
        assert!(!ends_send_status(&Event::ReceiveStarted, Some(7)));
    }

    #[test]
    fn a_refused_message_and_one_without_an_answer_are_marked_apart() {
        let mut store = test_store();
        let thread = Uuid::from_u128(1);
        for (timestamp, event, status) in [
            (1, Event::SendError { reason: "x".into(), timestamp: Some(1) }, SendStatus::Failed),
            (2, Event::SendUnconfirmed { timestamp: 2 }, SendStatus::Unconfirmed),
        ] {
            store.push_outgoing_pending(thread, "x".into(), timestamp);
            assert!(mark_unsent(&mut store, &event));
            assert!(!mark_unsent(&mut store, &Event::ReceiveStarted));
            assert_eq!(store.thread_messages(thread).last().unwrap().status, status);
        }
        let without_a_row = Event::SendError { reason: "x".into(), timestamp: None };
        assert!(!mark_unsent(&mut store, &without_a_row));
    }

    #[test]
    fn a_peer_that_is_not_an_account_identifier_opens_no_conversation() {
        let aci = Uuid::parse_str(RAW_UUID).unwrap();
        let key = [7u8; 32];
        let group = Uuid::new_v5(&Uuid::NAMESPACE_OID, &key);
        assert_eq!(peer_and_thread(RAW_UUID, None), Some((aci, aci)));
        assert_eq!(peer_and_thread(RAW_UUID, Some(&key)), Some((aci, group)));
        for peer in [format!("PNI:{RAW_UUID}"), Uuid::nil().to_string(), String::new()] {
            assert_eq!(peer_and_thread(&peer, None), None, "{:?}", peer);
        }
    }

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
                    sender: Uuid::nil(),
                    author_label: "caa0817c-396f-4f56-bb38-837eb29446a4".into(),
                    body: b.to_string(),
                    timestamp: *ts,
                    group: false,
                })
                .collect(),
            first_contact_ms: bodies.first().map(|(_, ts)| *ts).unwrap_or(0),
            phone: None,
            total_seen: bodies.len() as u32,
            senders: Default::default(),
        }
    }

    #[test]
    fn request_overview_row_shape() {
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
        let p = pending_req(&[("x", 1)]);
        assert_eq!(request_display_name(&store, uuid, &p), "uuid:caa0817c");
        let mut store = test_store();
        store.set_peer_username(uuid, "swordfish99");
        assert_eq!(request_display_name(&store, uuid, &p), "swordfish99");
        let mut named = pending_req(&[("x", 1)]);
        named.msgs[0].author_label = "Mallory".into();
        assert_eq!(request_display_name(&store, uuid, &named), "Mallory");
        store.set_thread_title(uuid, "Party Planning");
        assert_eq!(request_display_name(&store, uuid, &named), "Party Planning");
    }

    #[test]
    fn msgreq_info_text_exact_format() {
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
    fn a_request_is_deleted_on_yes_only() {
        assert!(deletes_request(Some(true)));
        assert!(!deletes_request(Some(false)), "No keeps the request");
        assert!(!deletes_request(None), "a dialog that failed keeps the request");
        assert!(!MSGREQ_DELETE_CONFIRM.to_lowercase().contains("block"));
    }

    #[test]
    fn account_menu_labels_match_the_match_arms_order() {
        assert_eq!(account_menu_labels(), ["Profile info", "Link new account", "Wipe and quit"]);
    }

    #[test]
    fn help_time_and_marks_explains_utc_and_checkmarks() {
        assert!(HELP_TIME_AND_MARKS.contains("UTC"));
        assert!(HELP_TIME_AND_MARKS.contains("17:20Z"));
        assert!(HELP_TIME_AND_MARKS.contains("Set timezone"));
        assert!(HELP_TIME_AND_MARKS.contains("One check"));
        assert!(HELP_TIME_AND_MARKS.contains("Two checks"));
        assert!(HELP_TIME_AND_MARKS.contains("not sent"));
    }

    #[test]
    fn help_names_only_what_the_app_and_the_build_guide_do() {
        let help = format!("{HELP_FIRST_STEPS}{HELP_TIME_AND_MARKS}{HELP_KEYS}");
        for old in ["alpha", "TODO", "All times", "join"] {
            assert!(!help.contains(old), "help still says {:?}", old);
        }
        assert!(HELP_KEYS.contains("save"));
    }

    #[test]
    fn link_refused_text_checks_the_phone_first_and_never_says_wipe() {
        let phone = LINK_REFUSED_TEXT.find("Linked devices").unwrap();
        let link = LINK_REFUSED_TEXT.find(account_menu_labels()[1].as_str()).unwrap();
        let kept = LINK_REFUSED_TEXT.find("Nothing stored here has been deleted").unwrap();
        assert!(phone < link && link < kept);
        assert!(!LINK_REFUSED_TEXT.to_lowercase().contains("wipe"));
    }

    #[test]
    fn account_unreadable_text_leads_neither_to_a_link_nor_to_a_wipe() {
        let text = ACCOUNT_UNREADABLE_TEXT.to_lowercase();
        assert!(text.contains("nothing was deleted") && text.contains("restart"));
        assert!(!text.contains("wipe") && !text.contains("link"));
    }

    #[test]
    fn relink_confirm_query_names_the_consequence() {
        assert!(RELINK_CONFIRM_QUERY.contains("no longer lists this device"));
        assert!(RELINK_CONFIRM_QUERY.contains("deletes the old account"));
        assert!(RELINK_CONFIRM_QUERY.contains("cannot be undone"));
    }

    #[test]
    fn wipe_confirm_query_names_the_consequence() {
        assert!(WIPE_CONFIRM_QUERY.contains("permanently deletes"));
        assert!(WIPE_CONFIRM_QUERY.contains("cannot be undone"));
    }

    #[test]
    fn is_sigchat_owned_dict_accepts_only_signal_and_sigchat_prefixes() {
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

    struct FakePddb {
        bases: std::cell::RefCell<Vec<(&'static str, Vec<&'static str>)>>,
        stuck: &'static str,
        empty: &'static [&'static str],
        state_key: &'static str,
        busy: bool,
    }

    impl FakePddb {
        fn new(bases: &[(&'static str, &[&'static str])]) -> Self {
            let bases = bases.iter().map(|(name, dicts)| (*name, dicts.to_vec())).collect();
            Self {
                bases: std::cell::RefCell::new(bases),
                stuck: "",
                empty: &[],
                state_key: "registration",
                busy: false,
            }
        }
    }

    impl WipeStorage for FakePddb {
        fn bases(&self) -> Vec<String> { self.bases.borrow().iter().map(|(b, _)| b.to_string()).collect() }

        fn dicts(&self, basis: Option<&str>) -> std::io::Result<Vec<String>> {
            let bases = self.bases.borrow();
            let listed = bases.iter().filter(|(b, _)| basis.is_none_or(|name| name == *b));
            Ok(listed.flat_map(|(_, dicts)| dicts.iter().map(|d| d.to_string())).collect())
        }

        fn keys(&self, dict: &str, basis: &str) -> std::io::Result<Vec<String>> {
            if self.busy {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            if self.empty.contains(&dict) || !self.dicts(Some(basis))?.iter().any(|d| d == dict) {
                return Ok(Vec::new());
            }
            Ok(vec![if dict == "signal.state" { self.state_key } else { "one" }.to_string()])
        }

        fn delete_dict(&self, dict: &str, basis: &str) -> std::io::Result<()> {
            if dict == self.stuck {
                return Err(std::io::ErrorKind::Other.into());
            }
            let mut bases = self.bases.borrow_mut();
            let dicts = &mut bases.iter_mut().find(|(b, _)| *b == basis).unwrap().1;
            let at = dicts.iter().position(|d| *d == dict).ok_or(std::io::ErrorKind::NotFound)?;
            dicts.remove(at);
            Ok(())
        }
    }

    #[test]
    fn a_wipe_clears_every_open_basis_and_nothing_foreign() {
        let pddb = FakePddb::new(&[
            (
                ".System",
                &["signal.state", "signal.protocol.aci.session", "sigchat.dialogue", "wifi.networks"],
            ),
            ("second", &["signal.sticker_packs", "signal.threads.aaaa", "sigchat.dialogue", "vault.totp"]),
        ]);
        assert_eq!(wipe_every_open_basis(&pddb), Wipe::Complete);
        assert_eq!(pddb.dicts(None).unwrap(), ["wifi.networks", "vault.totp"]);
    }

    #[test]
    fn a_wipe_that_leaves_something_does_not_say_complete() {
        let mut pddb = FakePddb::new(&[(".System", &["signal.state", "signal.contacts"])]);
        pddb.stuck = "signal.state";
        assert_eq!(wipe_every_open_basis(&pddb), Wipe::Left(1));
        assert_eq!(pddb.dicts(None).unwrap(), ["signal.state"]);
    }

    #[test]
    fn a_wipe_of_a_locked_storage_does_not_say_complete() {
        assert_eq!(wipe_every_open_basis(&FakePddb::new(&[])), Wipe::StorageLocked);
    }

    #[test]
    fn a_wipe_with_the_system_basis_locked_deletes_nothing() {
        let pddb = FakePddb::new(&[("second", &["signal.state", "sigchat.dialogue"])]);
        assert_eq!(wipe_every_open_basis(&pddb), Wipe::StorageLocked);
        assert_eq!(pddb.dicts(None).unwrap(), ["signal.state", "sigchat.dialogue"]);
        assert!(WIPE_LOCKED_TEXT.contains("Restart the device, enter your PIN"));
        assert!(WIPE_LOCKED_TEXT.contains("Until the restart, sigchat receives no messages."));
    }

    #[test]
    fn the_closing_text_claims_only_the_storage_that_is_open() {
        assert!(WIPE_COMPLETE_TEXT.contains("covers the storage that is unlocked now"));
        assert!(WIPE_COMPLETE_TEXT.contains("unlock that basis and wipe again"));
    }

    const LINKED: (&str, &[&str]) = (".System", &["signal.state", "sigchat.dialogue", "wifi.networks"]);

    fn second() -> Vec<String> { vec!["second".to_string()] }

    #[test]
    fn a_normal_device_raises_nothing() {
        for bases in
            [&[][..], &[LINKED], &[(".System", &["wifi.networks"])], &[LINKED, ("second", &["vault.totp"])]]
        {
            assert_eq!(look_elsewhere(&FakePddb::new(bases)).unwrap(), Elsewhere::Nothing);
        }
        assert_eq!(elsewhere_text(&Elsewhere::Nothing), None);
        assert!(!refuses_link(&Elsewhere::Nothing));
    }

    #[test]
    fn leftovers_beside_a_working_account_are_reported_and_never_lead_to_a_wipe() {
        let pddb = FakePddb::new(&[LINKED, ("second", &["signal.protocol.aci.session"])]);
        let found = look_elsewhere(&pddb).unwrap();
        assert_eq!(found, Elsewhere::Leftovers(second()));
        assert!(!refuses_link(&found));
        let text = elsewhere_text(&found).unwrap();
        assert!(text.contains("basis second") && text.contains("Nothing was deleted"));
        assert!(!text.to_lowercase().contains("wipe"));
    }

    #[test]
    fn an_account_only_in_a_second_basis_is_reported_and_refuses_a_link() {
        let mut pddb = FakePddb::new(&[(".System", &["wifi.networks"]), ("second", &["signal.state"])]);
        let found = look_elsewhere(&pddb).unwrap();
        assert_eq!(found, Elsewhere::OnlyThere(second()));
        assert!(refuses_link(&found));
        let text = elsewhere_text(&found).unwrap();
        assert!(text.contains("basis second") && text.contains("Nothing was deleted"));
        pddb = FakePddb::new(&[(".System", &["signal.state"]), ("second", &["signal.contacts"])]);
        pddb.state_key = "aci_identity_key_pair";
        assert_eq!(look_elsewhere(&pddb).unwrap(), Elsewhere::OnlyThere(second()));
    }

    #[test]
    fn a_locked_system_basis_is_reported_and_refuses_a_link() {
        let found = look_elsewhere(&FakePddb::new(&[("second", &["signal.state"])])).unwrap();
        assert_eq!(found, Elsewhere::SystemLocked);
        assert!(refuses_link(&found));
        assert!(!elsewhere_text(&found).unwrap().to_lowercase().contains("wipe"));
    }

    #[test]
    fn the_chat_librarys_record_or_an_empty_dictionary_raises_nothing() {
        let mut pddb = FakePddb::new(&[LINKED, ("second", &["sigchat.dialogue", "signal.contacts"])]);
        pddb.empty = &["signal.contacts"];
        assert_eq!(look_elsewhere(&pddb).unwrap(), Elsewhere::Nothing);
    }

    #[test]
    fn the_same_open_bases_are_reported_once() {
        let mut looked = Vec::new();
        let mut pddb = FakePddb::new(&[LINKED, ("second", &["signal.contacts"])]);
        pddb.busy = true;
        assert!(look_once(&pddb, &mut looked).is_err());
        pddb.busy = false;
        assert_eq!(look_once(&pddb, &mut looked).unwrap(), Elsewhere::Leftovers(second()));
        assert_eq!(look_once(&pddb, &mut looked).unwrap(), Elsewhere::Nothing);
        assert_eq!(look_once(&FakePddb::new(&[LINKED]), &mut looked).unwrap(), Elsewhere::Nothing);
        assert_eq!(look_once(&pddb, &mut looked).unwrap(), Elsewhere::Nothing);
    }

    #[test]
    fn the_same_bases_opened_in_another_order_are_not_reported_again() {
        let (two, three) = (("second", &["signal.contacts"][..]), ("third", &["vault.totp"][..]));
        let mut looked = Vec::new();
        let first = FakePddb::new(&[LINKED, two, three]);
        assert_eq!(look_once(&first, &mut looked).unwrap(), Elsewhere::Leftovers(second()));
        let swapped = FakePddb::new(&[LINKED, three, two]);
        assert_eq!(look_once(&swapped, &mut looked).unwrap(), Elsewhere::Nothing);
    }

    #[test]
    fn the_log_line_of_a_look_counts_the_bases_and_names_none() {
        for (found, expected) in [
            (Elsewhere::Nothing, "sigchat/basis: look ms=12 found=nothing bases=0"),
            (Elsewhere::Leftovers(second()), "sigchat/basis: look ms=12 found=leftovers bases=1"),
            (Elsewhere::OnlyThere(second()), "sigchat/basis: look ms=12 found=only-there bases=1"),
            (Elsewhere::SystemLocked, "sigchat/basis: look ms=12 found=system-locked bases=0"),
        ] {
            assert_eq!(look_line(12, &found), expected);
        }
    }

    #[test]
    fn long_basis_names_are_cut_to_fit_the_notice() {
        assert_eq!(basis_names(&["a".to_string(), "b".to_string()]), "a, b");
        let long = basis_names(&["x".repeat(64)]);
        assert_eq!(long.chars().count(), BASIS_NAMES_MAX);
        assert!(long.ends_with("..."));
    }

    #[test]
    fn help_time_and_marks_fits_its_modal() {
        assert!(
            estimated_modal_lines(HELP_TIME_AND_MARKS) <= MODAL_LINE_BUDGET,
            "help modal would clip: {} rows",
            estimated_modal_lines(HELP_TIME_AND_MARKS)
        );
    }
}
