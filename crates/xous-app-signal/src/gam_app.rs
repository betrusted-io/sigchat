use core::fmt::Write;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_channel::{Receiver, Sender};
use blitstr2::GlyphStyle;
use num_traits::*;
use uuid::Uuid;
use ux_api::minigfx::*;
use ux_api::service::api::Gid;
use xous::{CID, Message};
use xous_signal_worker::{Cmd, Event};

use crate::dialogue::{SendStatus, ThreadMessage};
use crate::store::MessageStore;

const SERVER_NAME_XAS: &str = "_xas_";

const INBOX_CAPACITY: usize = 5;

#[derive(Debug, num_derive::FromPrimitive, num_derive::ToPrimitive)]
enum XasOp {
    Redraw = 0,
    Rawkeys = 1,
    FocusChange = 2,
    WorkerEvent = 3,
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum Screen {
    Menu,
    About,
    Linking,
    Wiping,
    Linked { kind: LinkedKind },
    Home,
    Thread { uuid: Uuid },
    Settings,
    Profile,
    Help,
    NoInternet { next: NextScreenAfterInternet, reason: String },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NextScreenAfterInternet {
    Link,
    Home,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LinkedKind {
    Success,
    Failure,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MenuItem {
    Link,
    About,
    Help,
    WipeSettings,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SettingsItem {
    Profile,
    Help,
    About,
    Logout,
}

struct App {
    gam: gam::Gam,
    content: Gid,
    bounds: Point,
    screen: Screen,
    selected: MenuItem,
    linked: bool,
    store: MessageStore,
    llio: llio::Llio,
    home_focus: usize,
    compose_buffer: String,
    last_status: String,
    linking_in_progress: bool,
    settings_selected: SettingsItem,
    account_device_name: Option<String>,
    account_aci: Option<String>,
    account_phone: Option<String>,
    account_query_pending: bool,
    username_lookup_in_progress: bool,
    username_lookup_pending: Option<String>,
}

impl App {
    fn reset_to_unlinked(&mut self) {
        self.linked = false;
        self.store.clear();
        self.home_focus = 0;
        self.compose_buffer.clear();
        self.linking_in_progress = false;
        self.username_lookup_in_progress = false;
        self.username_lookup_pending = None;
        self.account_device_name = None;
        self.account_aci = None;
        self.account_phone = None;
        self.screen = Screen::Menu;
        self.selected = MenuItem::Link;
    }

    fn menu_items(&self) -> [Option<MenuItem>; 4] {
        if self.linked {
            [Some(MenuItem::About), Some(MenuItem::Help), None, None]
        } else {
            [Some(MenuItem::Link), Some(MenuItem::About), Some(MenuItem::Help), Some(MenuItem::WipeSettings)]
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        let items = self.menu_items();
        let visible: Vec<MenuItem> = items.iter().flatten().copied().collect();
        if visible.is_empty() {
            return;
        }
        let idx = visible.iter().position(|m| *m == self.selected).unwrap_or(0);
        let len = visible.len() as isize;
        let new = (idx as isize + delta).rem_euclid(len);
        self.selected = visible[new as usize];
    }

    fn render(&self) -> Result<(), String> {
        self.gam
            .draw_rectangle(
                self.content,
                Rectangle::new_with_style(
                    Point::new(0, 0),
                    self.bounds,
                    DrawStyle { fill_color: Some(PixelColor::Light), stroke_color: None, stroke_width: 0 },
                ),
            )
            .map_err(|e| format!("draw_rectangle: {:?}", e))?;

        let mut tv = TextView::new(
            self.content,
            TextBounds::BoundingBox(Rectangle::new(
                Point::new(8, 8),
                Point::new(self.bounds.x - 8, self.bounds.y - 8),
            )),
        );
        tv.border_width = 1;
        tv.draw_border = true;
        tv.clear_area = true;
        tv.rounded_border = Some(3);
        tv.style = match self.screen {
            Screen::Home | Screen::Thread { .. } => GlyphStyle::Bold,
            _ => GlyphStyle::Regular,
        };

        match &self.screen {
            Screen::Menu => self.write_menu(&mut tv.text)?,
            Screen::About => write!(
                tv.text,
                "About xas\n\n\
                 Unofficial Signal client\n\
                 for Xous on Precursor.\n\n\
                 Version: {}\n\
                 Author:  @tunnell\n\n\
                 github.com/tunnell/\n\
                  xous-app-signal\n\n\
                 What xas protects:\n\
                  - Messages are end-to-end\n\
                    encrypted via the Signal\n\
                    Protocol (the same Double\n\
                    Ratchet and post-quantum\n\
                    key agreement the official\n\
                    Signal app uses).\n\
                  - The connection to\n\
                    chat.signal.org is\n\
                    verified against Signal's\n\
                    own pinned Certificate\n\
                    Authority. The public\n\
                    web certificate bundle\n\
                    on your device is not\n\
                    trusted.\n\
                  - On Precursor every layer\n\
                    of hardware and software\n\
                    is inspectable. Keys are\n\
                    generated on the device\n\
                    and sealed there; they\n\
                    do not leave.\n\n\
                 What xas does NOT protect:\n\
                  - The phone you linked\n\
                    from. If your phone is\n\
                    compromised, the attacker\n\
                    can read messages out of\n\
                    Signal's plaintext buffer\n\
                    after they're decrypted.\n\
                  - Physical seizure plus\n\
                    knowledge of your PDDB\n\
                    passphrase.\n\
                  - Traffic-analysis: the\n\
                    fact that you're talking\n\
                    to chat.signal.org is\n\
                    visible to your network\n\
                    operator, even though\n\
                    contents aren't.\n\
                  - Disappearing-message\n\
                    timers (not yet shown).\n\n\
                 Built on:\n\
                  - presage v0.8.0-dev\n\
                  - libsignal-service-rs\n\
                  - libsignal v0.91.0\n\n\
                 Limitations (alpha):\n\
                  - No group chats\n\
                  - No attachments\n\
                  - Send takes 1-4 minutes\n\
                    (transport refactor\n\
                    pending)\n\
                  - 2.4 GHz Wi-Fi only\n\n\
                 Press Enter to return.",
                env!("CARGO_PKG_VERSION"),
            )
            .map_err(|e| format!("write About: {}", e))?,
            Screen::Linking => write!(
                tv.text,
                "Linking device...\n\n\
                 Connecting to Signal's servers and requesting a \
                 provisioning URL.\n\n\
                 The Signal server's certificate is verified against \
                 Signal's own pinned Certificate Authority. The public \
                 web certificate bundle on your device is not trusted \
                 for this.\n\n\
                 Linking takes a few minutes after you scan the QR. \
                 Don't power-cycle.\n\n\
                 Press Backspace to cancel.\n\n\
                 (Please wait.)"
            )
            .map_err(|e| format!("write Linking: {}", e))?,
            Screen::Wiping => write!(
                tv.text,
                "Wiping stored Signal data...\n\nThis can take a minute.\nDo not power off the device.",
            )
            .map_err(|e| format!("write Wiping: {}", e))?,
            Screen::Linked { kind } => {
                let title = match kind {
                    LinkedKind::Success => "Link succeeded",
                    LinkedKind::Failure => "Link failed",
                };
                let first_use_note = match kind {
                    LinkedKind::Success => {
                        "\n\nNote: first receive/send can take\nseveral minutes while key\nprovisioning finishes. Try\nreceiving first; later sends\nare fast."
                    }
                    LinkedKind::Failure => "",
                };
                write!(
                    tv.text,
                    "{}\n\n{}{}\n\nPress Enter to continue.",
                    title, self.last_status, first_use_note
                )
                .map_err(|e| format!("write Linked: {}", e))?
            }
            Screen::Home => self.write_home(&mut tv.text)?,
            Screen::Thread { uuid } => self.write_thread(&mut tv.text, uuid)?,
            Screen::Settings => self.write_settings(&mut tv.text)?,
            Screen::Profile => self.write_profile(&mut tv.text)?,
            Screen::Help => self.write_help(&mut tv.text)?,
            Screen::NoInternet { reason, .. } => self.write_no_internet(&mut tv.text, reason)?,
        }

        self.gam.post_textview(&mut tv).map_err(|e| format!("post_textview: {:?}", e))?;
        self.gam.redraw().map_err(|e| format!("redraw: {:?}", e))?;
        Ok(())
    }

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

    fn write_menu(&self, out: &mut String) -> Result<(), String> {
        let header = if self.linked { "Signal — linked" } else { "xas — Signal client" };
        write!(out, "{}\n{}\n\n", header, self.identity_line()).map_err(|e| format!("hdr: {}", e))?;
        for maybe in self.menu_items() {
            if let Some(item) = maybe {
                let mark = if item == self.selected { ">" } else { " " };
                let label = match item {
                    MenuItem::Link => "Link device",
                    MenuItem::About => "About",
                    MenuItem::Help => "Help",
                    MenuItem::WipeSettings => "Wipe settings",
                };
                write!(out, "{} {}\n", mark, label).map_err(|e| format!("item: {}", e))?;
            }
        }
        write!(out, "\nUp/Down: navigate\nEnter: select").map_err(|e| format!("foot: {}", e))
    }

    fn write_home(&self, out: &mut String) -> Result<(), String> {
        let total_unread: u32 = self.store.total_unread();
        if total_unread > 0 {
            writeln!(out, "xas                       {} unread", total_unread)
                .map_err(|e| format!("home hdr: {}", e))?;
        } else {
            writeln!(out, "xas").map_err(|e| format!("home hdr: {}", e))?;
        }
        writeln!(out, "{}", self.identity_line()).map_err(|e| format!("home ident: {}", e))?;
        writeln!(out, "{}", "-".repeat(45)).map_err(|e| format!("home rule: {}", e))?;

        if self.store.dialogues().is_empty() {
            writeln!(out).map_err(|e| format!("home empty: {}", e))?;
            writeln!(out, "      No conversations yet.").map_err(|e| format!("home empty: {}", e))?;
            writeln!(out).map_err(|e| format!("home empty: {}", e))?;
            writeln!(out, "  Wait for someone to message,").map_err(|e| format!("home empty: {}", e))?;
            writeln!(out, "  or press F1 to start one.").map_err(|e| format!("home empty: {}", e))?;
            writeln!(out).map_err(|e| format!("home empty: {}", e))?;
            writeln!(out, "  F1 New  F2 Sync  F3 Help  F4 Settings")
                .map_err(|e| format!("home empty: {}", e))?;
            return Ok(());
        }

        let now_ms = unix_now_ms();
        let focus = self.home_focus.min(self.store.dialogues().len().saturating_sub(1));

        for (i, d) in self.store.dialogues().iter().enumerate() {
            let focus_marker = if i == focus { '>' } else { ' ' };
            let unread_marker = if d.unread_count > 0 { '*' } else { ' ' };
            let timestamp = crate::dialogue::brief_relative(d.last_msg_ts, now_ms);

            let name =
                if d.is_group { format!("[group] {}", d.display_name) } else { d.display_name.clone() };
            let name_short = crate::dialogue::ellipsize(&name, 24);
            writeln!(out, "{} {:<24} {:>6}", focus_marker, name_short, timestamp)
                .map_err(|e| format!("home row name: {}", e))?;

            let status_glyph = match (d.last_msg_outgoing, d.last_msg_status) {
                (true, SendStatus::Pending) => "..",
                (true, SendStatus::Sent) => "v ",
                (true, SendStatus::Delivered) => "vv",
                (true, SendStatus::Failed) => "! ",
                _ => "  ",
            };
            let snippet_short = crate::dialogue::ellipsize(&d.last_msg_snippet, 26);
            let badge = if d.unread_count > 0 {
                let n = d.unread_count.min(99);
                format!("({})", n)
            } else {
                String::new()
            };
            writeln!(out, "{} {} {:<26} {:>4}", unread_marker, status_glyph, snippet_short, badge)
                .map_err(|e| format!("home row body: {}", e))?;

            writeln!(out, "{}", "-".repeat(45)).map_err(|e| format!("home sep: {}", e))?;
        }
        writeln!(out).map_err(|e| format!("home foot: {}", e))?;
        write!(out, "  ↑↓ Sel  Enter Open\n  F1 New  F2 Sync  F3 Help  F4 Settings")
            .map_err(|e| format!("home hint: {}", e))
    }

    fn write_thread(&self, out: &mut String, uuid: &Uuid) -> Result<(), String> {
        let summary = self.store.dialogues().iter().find(|d| d.uuid == *uuid);
        let is_group = summary.is_some_and(|d| d.is_group);
        let name = summary
            .map(|d| d.display_name.clone())
            .unwrap_or_else(|| format!("uuid:{:.8}", uuid.simple().to_string()));
        let header = if is_group { format!("[group] {}", name) } else { name };
        writeln!(out, "{}", header).map_err(|e| format!("thread hdr: {}", e))?;
        writeln!(out, "{}", "-".repeat(45)).map_err(|e| format!("thread rule: {}", e))?;

        let now_ms = unix_now_ms();
        let thread_msgs: Vec<&ThreadMessage> = self.store.thread_messages(*uuid).collect();

        if thread_msgs.is_empty() {
            writeln!(out).map_err(|e| format!("thread empty: {}", e))?;
            writeln!(out, "  (no messages in this thread)").map_err(|e| format!("thread empty: {}", e))?;
        } else {
            for m in &thread_msgs {
                let ts = crate::dialogue::brief_relative(m.timestamp, now_ms);
                let header_line = if m.outgoing {
                    let glyph = match m.status {
                        SendStatus::Pending => "..",
                        SendStatus::Sent => "v ",
                        SendStatus::Delivered => "vv",
                        SendStatus::Failed => "! ",
                    };
                    format!("You {}  {}", ts, glyph)
                } else {
                    format!("{} {}", crate::dialogue::ellipsize(&m.author_label, 22), ts)
                };
                writeln!(out, "{}", header_line).map_err(|e| format!("thread row hdr: {}", e))?;
                writeln!(out, "  {}", crate::dialogue::ellipsize(&m.body, 70))
                    .map_err(|e| format!("thread row body: {}", e))?;
                writeln!(out).map_err(|e| format!("thread row sep: {}", e))?;
            }
        }
        writeln!(out, "{}", "-".repeat(45)).map_err(|e| format!("thread foot rule: {}", e))?;
        if is_group {
            writeln!(out, "Group chat: reply not supported yet")
                .map_err(|e| format!("thread group note: {}", e))?;
            write!(out, "Enter/Esc Back  F4 Settings").map_err(|e| format!("thread hint: {}", e))?;
            return Ok(());
        }
        writeln!(out, "> {}_", crate::dialogue::ellipsize(&self.compose_buffer, 30))
            .map_err(|e| format!("thread compose: {}", e))?;
        write!(out, "Enter Send  Esc Back  F4 Settings").map_err(|e| format!("thread hint: {}", e))?;
        Ok(())
    }

    fn settings_items(&self) -> [SettingsItem; 4] {
        [SettingsItem::Profile, SettingsItem::Help, SettingsItem::About, SettingsItem::Logout]
    }

    fn settings_move(&mut self, delta: isize) {
        let items = self.settings_items();
        let idx = items.iter().position(|s| *s == self.settings_selected).unwrap_or(0);
        let len = items.len() as isize;
        let new = (idx as isize + delta).rem_euclid(len);
        self.settings_selected = items[new as usize];
    }

    fn write_settings(&self, out: &mut String) -> Result<(), String> {
        write!(out, "Settings\n\n").map_err(|e| format!("set hdr: {}", e))?;
        for item in self.settings_items() {
            let mark = if item == self.settings_selected { ">" } else { " " };
            let label = match item {
                SettingsItem::Profile => "Profile",
                SettingsItem::Help => "Help",
                SettingsItem::About => "About",
                SettingsItem::Logout => "Logout",
            };
            writeln!(out, "{} {}", mark, label).map_err(|e| format!("set item: {}", e))?;
        }
        write!(out, "\n↑↓ Sel  Enter Open  Esc Back").map_err(|e| format!("set foot: {}", e))
    }

    fn write_profile(&self, out: &mut String) -> Result<(), String> {
        let none = "(not loaded)";
        let device = self.account_device_name.as_deref().unwrap_or(none);
        let phone = self.account_phone.as_deref().unwrap_or(none);
        let aci = self.account_aci.as_deref().unwrap_or(none);
        write!(
            out,
            "Profile\n\n\
             Name:     {}\n\
             Number:   {}\n\
             Username: (not available)\n\n\
             ACI:      {}\n\n\
             (Username read isn't exposed\n\
              by libsignal; the primary\n\
              phone holds that state.)\n\n\
             Press Enter to return.",
            device, phone, aci,
        )
        .map_err(|e| format!("profile: {}", e))
    }

    fn write_help(&self, out: &mut String) -> Result<(), String> {
        write!(
            out,
            "Help\n\n\
             xas — Signal client for Precursor (Xous OS). \
             Status: alpha.\n\n\
             Wi-Fi (do this first, in shellchat, before opening xas):\n\
               wlan off\n\
               wlan on\n\
               ssid scan\n\
               wlan status   (until 'Connected')\n\
               net ping 1.1.1.1\n\
             Use one SSID only — no roaming support yet.\n\n\
             Known limits:\n\
              - Send may fail (WS keepalive)\n\
              - No group chats\n\
              - No images / attachments\n\
              - No history scroll / search\n\n\
             File a bug: github.com/tunnell/xous-app-signal/issues\n\n\
             Full FAQ: see FAQ.md in repo.\n\n\
             Press Enter to return."
        )
        .map_err(|e| format!("help: {}", e))
    }

    fn write_no_internet(&self, out: &mut String, reason: &str) -> Result<(), String> {
        write!(
            out,
            "No internet\n\n\
             {}\n\n\
             Connect Wi-Fi from shellchat (run there, not here):\n\n\
               wlan off\n\
               wlan on\n\
               ssid scan\n\
               wlan status   (until 'Connected')\n\
               net ping 1.1.1.1\n\n\
             2.4 GHz networks only — 5 GHz isn't supported. \
             Use a saved SSID, or set one with `wlan setssid` and \
             `wlan setpass`.\n\n\
             Press Enter to retry.",
            reason
        )
        .map_err(|e| format!("no-internet: {}", e))
    }
}

fn is_compose_char(c: char) -> bool { c.is_alphanumeric() || c == ' ' || c.is_ascii_punctuation() }

fn seed_mock_messages_if_requested(app: &mut App) {
    if std::env::var("XAS_MOCK_MESSAGES").ok().as_deref() != Some("1") {
        return;
    }
    log::info!("xas/gam_app: XAS_MOCK_MESSAGES=1 — seeding mock history");

    let now_ms = unix_now_ms();
    let alice = Uuid::from_u128(0x0a11ce_aaaaaa_bbbbbb_cccccc_dddddd_001);
    let bob = Uuid::from_u128(0x0b0b_bbbbbb_cccccc_dddddd_eeeeee_002);
    let dad = Uuid::from_u128(0xdad0_cccccc_dddddd_eeeeee_ffffff_003);
    let unknown = Uuid::from_u128(0x9999_dddddd_eeeeee_ffffff_111111_004);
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

    app.store.seed(mocks.iter().map(|(uuid, label, body, age_ms, outgoing, status, group)| ThreadMessage {
        uuid: *uuid,
        author_label: label.to_string(),
        body: body.to_string(),
        timestamp: now_ms.saturating_sub(*age_ms),
        outgoing: *outgoing,
        status: *status,
        read: *outgoing,
        group: *group,
    }));
    app.linked = true;
    app.screen = Screen::Home;
    app.home_focus = 0;
}

fn unix_now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn send_compose(app: &mut App, cmd_tx: &Sender<Cmd>, recipient_uuid: Uuid, trigger: &str) {
    if app.store.is_group_thread(recipient_uuid) {
        log::info!("xas/gam_app: {} blocked — group thread, 1:1 send would misdeliver", trigger);
        app.last_status = "Group reply not supported yet".to_string();
        return;
    }
    let body = std::mem::take(&mut app.compose_buffer);
    let send_ts = unix_now_ms();
    let recipient_str = recipient_uuid.to_string();
    log::info!("xas/gam_app: {} to={} ({} body bytes) ts={}", trigger, recipient_str, body.len(), send_ts,);
    app.store.push_outgoing_pending(recipient_uuid, body.clone(), send_ts);
    if let Err(e) =
        cmd_tx.send_blocking(Cmd::SendMessage { recipient: recipient_str, body, timestamp: send_ts })
    {
        log::warn!("xas/gam_app: Cmd::SendMessage send err: {:?}", e);
        app.store.mark_send_failed(send_ts);
    }
}

fn looks_like_signal_username(s: &str) -> bool {
    let (nick, rest) = match s.split_once('.') {
        Some(parts) => parts,
        None => return false,
    };
    if !(3..=32).contains(&nick.len()) {
        return false;
    }
    if !nick.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    if !(2..=9).contains(&rest.len()) {
        return false;
    }
    rest.chars().all(|c| c.is_ascii_digit())
}

fn drive_wipe_settings(app: &mut App, cmd_tx: &Sender<Cmd>, modals_xns: &xous_names::XousNames) {
    let modals = match modals::Modals::new(modals_xns) {
        Ok(m) => m,
        Err(e) => {
            log::warn!("xas/gam_app: drive_wipe_settings - Modals init err: {:?}", e);
            return;
        }
    };
    let confirm = modals
        .alert_builder(
            "Wipe settings?\n\nErases link state, keys,\ncontacts and profiles.\nStored message history\nis NOT erased.\n\nRuns for minutes and\nthe device stays busy.\nDo not power off.\n\nYou will need to scan\nthe QR code again.",
        )
        .field(Some("type 'yes' to confirm".to_string()), None)
        .build();
    let confirmed = match confirm {
        Ok(payloads) => payloads.first().as_str().trim().eq_ignore_ascii_case("yes"),
        Err(_) => false,
    };
    if !confirmed {
        log::info!("xas/gam_app: Wipe settings cancelled");
        return;
    }
    log::info!("xas/gam_app: Wipe settings confirmed; sending Cmd::Logout");
    app.screen = Screen::Wiping;
    app.render().ok();
    if let Err(e) = cmd_tx.send_blocking(Cmd::Logout) {
        log::warn!("xas/gam_app: Cmd::Logout (wipe) send err: {:?}", e);
        app.screen = Screen::Menu;
        app.render().ok();
        let _ = modals.show_notification(
            "Wipe failed:\n\
             worker not reachable.\n\
             The app may need a restart.",
            None,
        );
    }
}

fn drive_logout(cmd_tx: &Sender<Cmd>, modals_xns: &xous_names::XousNames) {
    let modals = match modals::Modals::new(modals_xns) {
        Ok(m) => m,
        Err(e) => {
            log::warn!("xas/gam_app: drive_logout — Modals init err: {:?}", e);
            return;
        }
    };
    let confirm = modals
        .alert_builder("Logout?\nThis wipes link state.\nYou will need to scan\nthe QR code again.")
        .field(Some("type 'yes' to confirm".to_string()), None)
        .build();
    let confirmed = match confirm {
        Ok(payloads) => payloads.first().as_str().trim().eq_ignore_ascii_case("yes"),
        Err(_) => false,
    };
    if !confirmed {
        log::info!("xas/gam_app: Logout cancelled");
        return;
    }
    log::info!("xas/gam_app: Logout confirmed; sending Cmd::Logout");
    if let Err(e) = cmd_tx.send_blocking(Cmd::Logout) {
        log::warn!("xas/gam_app: Cmd::Logout send err: {:?}", e);
        let _ = modals.show_notification(
            "Logout failed:\n\
             worker not reachable.\n\
             The app may need a restart.",
            None,
        );
    }
}

fn drive_new_chat(app: &mut App, cmd_tx: &Sender<Cmd>, modals_xns: &xous_names::XousNames) {
    let modals = match modals::Modals::new(modals_xns) {
        Ok(m) => m,
        Err(e) => {
            log::warn!("xas/gam_app: F1 new chat — Modals::new err {:?}", e);
            return;
        }
    };
    let raw = match modals.alert_builder("New chat — username (name.000)").field(None, None).build() {
        Ok(payloads) => payloads.first().as_str().trim().to_string(),
        Err(e) => {
            log::info!("xas/gam_app: F1 new chat cancelled / err: {:?}", e);
            return;
        }
    };
    if raw.is_empty() {
        return;
    }
    if let Ok(uuid) = Uuid::parse_str(&raw) {
        app.screen = Screen::Thread { uuid };
        app.compose_buffer.clear();
        return;
    }
    if looks_like_signal_username(&raw) {
        if app.username_lookup_in_progress {
            let _ = modals.show_notification("Already looking up a\nusername; please wait.", None);
            return;
        }
        log::info!("xas/gam_app: F1 username lookup {:?}", raw);
        if let Err(e) = cmd_tx.send_blocking(Cmd::ResolveUsername(raw.clone())) {
            log::warn!("xas/gam_app: Cmd::ResolveUsername send err: {:?}", e);
            let _ = modals.show_notification("Lookup failed:\nworker not reachable.", None);
            return;
        }
        app.username_lookup_in_progress = true;
        app.username_lookup_pending = Some(raw.clone());
        let _ = modals.show_notification(&format!("Looking up\n{}\non the server...", raw), None);
        return;
    }
    if raw.starts_with('+') && raw.len() > 1 && raw[1..].chars().all(|c| c.is_ascii_digit()) {
        log::info!("xas/gam_app: F1 phone lookup not supported (CDSI disabled)");
        let _ = modals.show_notification(
            "Phone numbers are not\n\
             supported. Ask for their\n\
             username instead\n\
             (looks like name.000).",
            None,
        );
        return;
    }
    log::info!("xas/gam_app: F1 unrecognized input {:?}", raw);
    let _ = modals.show_notification("Not a username.\nFormat: name.000", None);
}

pub fn run(cmd_tx: Sender<Cmd>, event_rx: Receiver<Event>) -> Result<(), String> {
    log::info!("xas/gam_app: starting GAM-rendered loop");

    let xns = xous_names::XousNames::new().map_err(|e| format!("XousNames::new: {:?}", e))?;
    let sid = xns.register_name(SERVER_NAME_XAS, None).map_err(|e| format!("register_name: {:?}", e))?;

    let gam = gam::Gam::new(&xns).map_err(|e| format!("Gam::new: {:?}", e))?;
    let token = gam
        .register_ux(gam::UxRegistration {
            app_name: String::from(gam::APP_NAME_XAS),
            ux_type: gam::UxType::Chat,
            predictor: None,
            listener: sid.to_array(),
            redraw_id: XasOp::Redraw.to_u32().unwrap(),
            gotinput_id: None,
            audioframe_id: None,
            rawkeys_id: Some(XasOp::Rawkeys.to_u32().unwrap()),
            focuschange_id: Some(XasOp::FocusChange.to_u32().unwrap()),
        })
        .map_err(|e| format!("register_ux: {:?}", e))?
        .ok_or_else(|| "register_ux returned None token".to_string())?;
    log::info!("xas/gam_app: GAM token = {:x?}", token);

    let content = gam.request_content_canvas(token).map_err(|e| format!("canvas: {:?}", e))?;
    let bounds = gam.get_canvas_bounds(content).map_err(|e| format!("bounds: {:?}", e))?;
    log::info!("xas/gam_app: canvas {:?}, bounds {:?}", content, bounds);

    let _ = gam.allow_mainmenu();

    let pending_events: Arc<Mutex<VecDeque<Event>>> = Arc::new(Mutex::new(VecDeque::new()));
    let self_cid: CID = xous::connect(sid).map_err(|e| format!("self-connect: {:?}", e))?;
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
                        Message::new_scalar(XasOp::WorkerEvent.to_usize().unwrap(), 0, 0, 0, 0),
                    );
                }
                log::warn!("xas/gam_app: event forwarder exited (event_rx closed)");
            })
            .map_err(|e| format!("spawn forwarder: {}", e))?;
    }

    let modals_xns = xous_names::XousNames::new().map_err(|e| format!("XousNames for modals: {:?}", e))?;

    let mut app = App {
        gam,
        content,
        bounds,
        screen: Screen::Menu,
        selected: MenuItem::Link,
        linked: false,
        store: MessageStore::new(INBOX_CAPACITY),
        llio: llio::Llio::new(&xns),
        home_focus: 0,
        compose_buffer: String::new(),
        last_status: String::new(),
        linking_in_progress: false,
        settings_selected: SettingsItem::Profile,
        account_device_name: None,
        account_aci: None,
        account_phone: None,
        account_query_pending: false,
        username_lookup_in_progress: false,
        username_lookup_pending: None,
    };
    seed_mock_messages_if_requested(&mut app);
    app.render().ok();

    loop {
        let msg = xous::receive_message(sid).map_err(|e| format!("receive: {:?}", e))?;
        match FromPrimitive::from_usize(msg.body.id()) {
            Some(XasOp::Redraw) => {
                app.render().ok();
            }
            Some(XasOp::Rawkeys) => {
                xous::msg_scalar_unpack!(msg, k1, k2, k3, k4, {
                    let keys = [
                        char::from_u32(k1 as u32).unwrap_or('\u{0}'),
                        char::from_u32(k2 as u32).unwrap_or('\u{0}'),
                        char::from_u32(k3 as u32).unwrap_or('\u{0}'),
                        char::from_u32(k4 as u32).unwrap_or('\u{0}'),
                    ];
                    log::info!("xas/gam_app: keys {:?}", keys);
                    handle_keys(&mut app, keys, &cmd_tx, &event_rx, &modals_xns);
                });
            }
            Some(XasOp::FocusChange) => {
                xous::msg_scalar_unpack!(msg, new_state_code, _, _, _, {
                    let new_state = gam::FocusState::convert_focus_change(new_state_code);
                    log::info!("xas/gam_app: focus change -> {:?}", new_state);
                    if matches!(new_state, gam::FocusState::Foreground) {
                        if !app.linked && app.account_aci.is_none() {
                            log::info!("xas/gam_app: foreground while unlinked — querying account state");
                            match cmd_tx.send_blocking(Cmd::GetAccountInfo) {
                                Ok(()) => app.account_query_pending = true,
                                Err(e) => log::warn!("xas/gam_app: Cmd::GetAccountInfo send err: {:?}", e),
                            }
                        }
                        if let Err(e) = app.render() {
                            log::warn!("xas/gam_app: render after focus: {}", e);
                        }
                    }
                });
            }
            Some(XasOp::WorkerEvent) => {
                let drained: Vec<Event> = {
                    let mut q = pending_events.lock().unwrap();
                    q.drain(..).collect()
                };
                for ev in drained {
                    handle_worker_event(&mut app, ev, &cmd_tx, &modals_xns);
                }
                if let Err(e) = app.render() {
                    log::warn!("xas/gam_app: render after WorkerEvent: {}", e);
                }
            }
            _ => {
                log::debug!("xas/gam_app: unknown msg id={}", msg.body.id());
            }
        }
    }
}

fn handle_keys(
    app: &mut App,
    keys: [char; 4],
    cmd_tx: &Sender<Cmd>,
    event_rx: &Receiver<Event>,
    modals_xns: &xous_names::XousNames,
) {
    for &k in keys.iter() {
        if k == '\u{0}' {
            continue;
        }
        match (&app.screen, k) {
            (Screen::Menu, '↑') => app.move_cursor(-1),
            (Screen::Menu, '↓') => app.move_cursor(1),
            (Screen::Menu, '∴') | (Screen::Menu, '\u{d}') => match app.selected {
                MenuItem::Link => match check_internet(modals_xns) {
                    Ok(()) => drive_link(app, cmd_tx, event_rx, modals_xns),
                    Err(reason) => {
                        log::info!("xas/gam_app: preflight failed before Link: {}", reason);
                        app.screen = Screen::NoInternet { next: NextScreenAfterInternet::Link, reason };
                    }
                },
                MenuItem::About => app.screen = Screen::About,
                MenuItem::Help => app.screen = Screen::Help,
                MenuItem::WipeSettings => drive_wipe_settings(app, cmd_tx, modals_xns),
            },
            (Screen::Menu, '\u{1b}') if app.linked => {
                app.screen = Screen::Home;
                app.selected = MenuItem::About;
            }
            (Screen::About, '∴') | (Screen::About, '\u{d}') => {
                app.screen = if app.linked { Screen::Home } else { Screen::Menu };
            }
            (Screen::Linked { .. }, '∴') | (Screen::Linked { .. }, '\u{d}') => {
                if app.linked {
                    match check_internet(modals_xns) {
                        Ok(()) => {
                            app.screen = Screen::Home;
                            app.home_focus = 0;
                        }
                        Err(reason) => {
                            log::info!("xas/gam_app: preflight failed before Home: {}", reason);
                            app.screen = Screen::NoInternet { next: NextScreenAfterInternet::Home, reason };
                        }
                    }
                } else {
                    app.screen = Screen::Menu;
                    app.selected = MenuItem::Link;
                }
                app.last_status.clear();
            }
            (Screen::NoInternet { next, .. }, '∴') | (Screen::NoInternet { next, .. }, '\u{d}') => {
                let next = *next;
                match check_internet(modals_xns) {
                    Ok(()) => match next {
                        NextScreenAfterInternet::Link => drive_link(app, cmd_tx, event_rx, modals_xns),
                        NextScreenAfterInternet::Home => {
                            app.screen = Screen::Home;
                            app.home_focus = 0;
                        }
                    },
                    Err(reason) => {
                        log::info!("xas/gam_app: preflight retry still failing: {}", reason);
                        app.screen = Screen::NoInternet { next, reason };
                    }
                }
            }
            (Screen::NoInternet { .. }, '\u{1b}') | (Screen::NoInternet { .. }, '\u{8}') => {
                app.screen = if app.linked { Screen::Home } else { Screen::Menu };
                app.selected = MenuItem::Link;
            }
            (Screen::Linking, '\u{1b}') | (Screen::Linking, '\u{8}') => {
                log::info!("xas/gam_app: cancel link via Esc/backspace");
                if let Err(e) = cmd_tx.send_blocking(Cmd::LinkCancel) {
                    log::warn!("xas/gam_app: Cmd::LinkCancel send err: {:?}", e);
                }
                app.linking_in_progress = false;
                app.screen = Screen::Menu;
                app.selected = MenuItem::Link;
                app.last_status.clear();
            }
            (Screen::Home, '↑') => {
                app.home_focus = app.home_focus.saturating_sub(1);
            }
            (Screen::Home, '↓') => {
                let max = app.store.dialogues().len().saturating_sub(1);
                if app.home_focus < max {
                    app.home_focus += 1;
                }
            }
            (Screen::Home, '∴') | (Screen::Home, '\u{d}') => {
                if let Some(d) = app.store.dialogues().get(app.home_focus) {
                    let opened = d.uuid;
                    app.store.mark_thread_read(opened);
                    app.screen = Screen::Thread { uuid: opened };
                }
            }
            (Screen::Home, '☰') | (Screen::Home, '\u{1b}') => {
                app.screen = Screen::Settings;
                app.settings_selected = SettingsItem::Profile;
            }
            (Screen::Home, '\u{11}') => {
                drive_new_chat(app, cmd_tx, modals_xns);
            }
            (Screen::Home, '\u{12}') => {
                log::info!("xas/gam_app: F2 sync requested");
                if let Err(e) = cmd_tx.send_blocking(Cmd::SyncContacts) {
                    log::warn!("xas/gam_app: Cmd::SyncContacts send err: {:?}", e);
                    if let Ok(modals) = modals::Modals::new(modals_xns) {
                        let _ = modals.show_notification("Sync send failed:\nworker not reachable.", None);
                    }
                } else if let Ok(modals) = modals::Modals::new(modals_xns) {
                    let _ = modals.show_notification(
                        "Syncing contacts from\nthe linked phone...\n\
                         (this can take a minute)",
                        None,
                    );
                }
            }
            (Screen::Home, '\u{13}') => {
                app.screen = Screen::Help;
            }
            (Screen::Home, '\u{14}') => {
                app.screen = Screen::Settings;
                app.settings_selected = SettingsItem::Profile;
            }
            (Screen::Thread { uuid }, '∴') | (Screen::Thread { uuid }, '\u{d}') => {
                if app.compose_buffer.is_empty() {
                    app.screen = Screen::Home;
                } else {
                    send_compose(app, cmd_tx, *uuid, "send");
                }
            }
            (Screen::Thread { .. }, '\u{8}') => {
                app.compose_buffer.pop();
            }
            (Screen::Thread { .. }, c) if is_compose_char(c) => {
                app.compose_buffer.push(c);
            }
            (Screen::Thread { uuid }, '\u{11}') => {
                if !app.compose_buffer.is_empty() {
                    send_compose(app, cmd_tx, *uuid, "F1 send");
                }
            }
            (Screen::Thread { .. }, '\u{14}') => {
                app.screen = Screen::Settings;
                app.settings_selected = SettingsItem::Profile;
            }
            (Screen::Thread { .. }, '\u{13}') => {
                app.screen = Screen::Help;
            }
            (Screen::Settings, '↑') => app.settings_move(-1),
            (Screen::Settings, '↓') => app.settings_move(1),
            (Screen::Settings, '∴') | (Screen::Settings, '\u{d}') => match app.settings_selected {
                SettingsItem::Profile => {
                    if app.account_aci.is_none() {
                        log::info!(
                            "xas/gam_app: Profile entry, account info not loaded — sending Cmd::GetAccountInfo"
                        );
                        match cmd_tx.send_blocking(Cmd::GetAccountInfo) {
                            Ok(()) => app.account_query_pending = true,
                            Err(e) => log::warn!("xas/gam_app: Cmd::GetAccountInfo send err: {:?}", e),
                        }
                    }
                    app.screen = Screen::Profile;
                }
                SettingsItem::Help => app.screen = Screen::Help,
                SettingsItem::About => app.screen = Screen::About,
                SettingsItem::Logout => drive_logout(cmd_tx, modals_xns),
            },
            (Screen::Settings, '\u{1b}') | (Screen::Settings, '☰') | (Screen::Settings, '\u{11}') => {
                app.screen = Screen::Home;
            }
            (Screen::Profile, '∴')
            | (Screen::Profile, '\u{d}')
            | (Screen::Profile, '\u{1b}')
            | (Screen::Profile, '\u{11}') => {
                app.screen = Screen::Settings;
            }
            (Screen::Help, '∴')
            | (Screen::Help, '\u{d}')
            | (Screen::Help, '\u{1b}')
            | (Screen::Help, '\u{11}') => {
                app.screen = Screen::Home;
            }
            (Screen::About, '\u{11}') | (Screen::About, '\u{1b}') => {
                app.screen = if app.linked { Screen::Home } else { Screen::Menu };
            }
            _ => {}
        }
    }
    if let Err(e) = app.render() {
        log::warn!("render: {}", e);
    }
}

fn handle_worker_event(
    app: &mut App,
    event: Event,
    cmd_tx: &Sender<Cmd>,
    modals_xns: &xous_names::XousNames,
) {
    match event {
        Event::LinkUrl(url) => {
            #[cfg(feature = "link-uri-uart")]
            log::info!("xas/gam_app: link URL = {}", url);
            #[cfg(not(feature = "link-uri-uart"))]
            log::info!("xas/gam_app: link URL received ({} bytes)", url.len());
            if app.linking_in_progress {
                if let Ok(modals) = modals::Modals::new(modals_xns) {
                    let _ = modals.show_notification(
                        "Signal on phone.\n\
                         Scan QR, then press any key.\n\
                         Don't transfer old messages.",
                        Some(&url),
                    );
                }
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
            app.last_status = format!("device: {}\naci:    {}\nphone:  {}", device_name, aci, phone);
            app.account_device_name = Some(device_name);
            app.account_aci = Some(aci);
            app.account_phone = Some(phone);
            log::info!("xas/gam_app: sending Cmd::StartReceive");
            match cmd_tx.send_blocking(Cmd::StartReceive) {
                Ok(()) => log::info!("xas/gam_app: Cmd::StartReceive sent ok"),
                Err(e) => log::warn!("xas/gam_app: Cmd::StartReceive send err: {:?}", e),
            }
        }
        Event::LinkError(msg) => {
            log::warn!("xas/gam_app: LinkError: {}", msg);
            if !app.linking_in_progress {
                log::info!("xas/gam_app: ignoring late LinkError (link not in progress; user cancelled)");
                return;
            }
            app.linking_in_progress = false;
            app.screen = Screen::Linked { kind: LinkedKind::Failure };
            app.last_status = msg;
        }
        Event::StaleStoreDetected => {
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
        Event::Message {
            sender,
            sender_phone,
            sender_name,
            body,
            timestamp,
            group_master_key,
            group_title: _,
            outgoing: _,
        } => {
            let author_label =
                sender_name.clone().or_else(|| sender_phone.clone()).unwrap_or_else(|| sender.clone());
            log::info!(
                "xas/gam_app: inbound message from {} ({} bytes) group={}",
                presage_store_pddb::log_id(&author_label),
                body.len(),
                group_master_key.is_some(),
            );
            let sender_uuid = Uuid::parse_str(&sender).unwrap_or_else(|_| {
                log::warn!("xas/gam_app: sender {:?} doesn't parse as UUID; using nil", sender);
                Uuid::nil()
            });
            let (uuid, group) = match &group_master_key {
                Some(key) => (Uuid::new_v5(&Uuid::NAMESPACE_OID, key), true),
                None => (sender_uuid, false),
            };
            app.store.push_incoming(uuid, author_label, body, timestamp, group);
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
            if !app.store.mark_send_delivered(timestamp) {
                log::info!("xas/gam_app: SendComplete ts={} with no matching pending row", timestamp);
            }
        }
        Event::DeliveryReceipt { timestamps, sender } => {
            for ts in timestamps {
                if app.store.mark_send_delivered(ts) {
                    log::info!(
                        "xas/gam_app: delivery receipt from {} confirms ts={}",
                        presage_store_pddb::log_id(&sender),
                        ts,
                    );
                } else {
                    log::info!("xas/gam_app: DeliveryReceipt ts={} with no matching row", ts);
                }
            }
        }
        Event::SendError { reason, timestamp } => {
            let matched = timestamp.is_some_and(|ts| app.store.mark_send_failed(ts));
            if !matched {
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
                log::info!("xas/gam_app: account found on an unlinked UI — resuming linked state");
                app.linked = true;
                app.screen = Screen::Home;
                app.home_focus = 0;
                if let Err(e) = cmd_tx.send_blocking(Cmd::StartReceive) {
                    log::warn!("xas/gam_app: Cmd::StartReceive send err: {:?}", e);
                }
                let _ = app.render();
            } else if matches!(app.screen, Screen::Profile) {
                let _ = app.render();
            }
        }
        Event::AccountInfo(Err(reason)) => {
            app.account_query_pending = false;
            log::warn!("xas/gam_app: AccountInfo Err: {}", reason);
        }
        Event::ContactResolved { aci_uuid, name } => {
            log::info!("xas/gam_app: ContactResolved {} → {:?}", aci_uuid, name);
            if app.store.resolve_author_labels(aci_uuid, &name)
                && matches!(app.screen, Screen::Home | Screen::Thread { .. })
            {
                let _ = app.render();
            }
        }
        Event::SyncComplete => {
            log::info!("xas/gam_app: SyncComplete");
            if matches!(app.screen, Screen::Home | Screen::Thread { .. } | Screen::Settings) {
                let _ = app.render();
            }
        }
        Event::SyncError(reason) => {
            log::warn!("xas/gam_app: SyncError: {}", reason);
        }
        Event::LoggedOut => {
            log::info!("xas/gam_app: LoggedOut — resetting App state");
            app.reset_to_unlinked();
            app.last_status.clear();
            let _ = app.render();
        }
        Event::SignalAuthExpired(reason) => {
            log::warn!("xas/gam_app: SignalAuthExpired: {}", reason);
            app.reset_to_unlinked();
            app.last_status = format!("Signal authentication expired:\n{}\n\nPlease re-link.", reason);
            let _ = app.render();
        }
        Event::SignalConflictingDevice(reason) => {
            log::warn!("xas/gam_app: SignalConflictingDevice: {}", reason);
            app.reset_to_unlinked();
            app.last_status = format!("Another device took over:\n{}\n\nPlease re-link.", reason);
            let _ = app.render();
        }
        Event::UsernameResolveResult(result) => {
            log::info!("xas/gam_app: UsernameResolveResult: {:?}", result);
            handle_username_resolve_result(app, result);
        }
        Event::Pong | Event::Whoami(_) => {}
    }
}

fn handle_username_resolve_result(app: &mut App, result: Result<Option<Uuid>, String>) {
    if !app.username_lookup_in_progress {
        return;
    }
    app.username_lookup_in_progress = false;
    match result {
        Ok(Some(uuid)) => {
            log::info!("xas/gam_app: username resolved to {}", presage_store_pddb::log_id(&uuid.to_string()));
            if let Some(name) = app.username_lookup_pending.take() {
                app.store.resolve_author_labels(uuid, &name);
            }
            app.screen = Screen::Thread { uuid };
            let _ = app.render();
        }
        Ok(None) => {
            log::info!("xas/gam_app: username not found");
            app.last_status = "Username not found.".to_string();
            let _ = app.render();
        }
        Err(reason) => {
            log::warn!("xas/gam_app: username lookup err: {}", reason);
            app.last_status = format!("Lookup failed:\n{}", reason);
            let _ = app.render();
        }
    }
}

#[cfg(not(target_os = "xous"))]
fn next_attempt_device_name() -> String {
    let Ok(home) = std::env::var("HOME") else {
        return "xas".to_string();
    };
    let path = std::path::PathBuf::from(home).join(".xas-link-attempts");
    let n: u32 = std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let _ = std::fs::write(&path, format!("{}", n + 1));
    format!("xas{}", n)
}

#[cfg(target_os = "xous")]
fn next_attempt_device_name() -> String { "xas".to_string() }

fn check_internet(xns: &xous_names::XousNames) -> Result<(), String> {
    if std::env::var("XAS_BYPASS_PREFLIGHT").is_ok() {
        return Ok(());
    }
    let com = match com::Com::new(xns) {
        Ok(c) => c,
        Err(_) => return Ok(()),
    };
    let status = match com.wlan_status() {
        Ok(s) => s,
        Err(e) => {
            return Err(format!("COM didn't respond: {:?}", e));
        }
    };
    if status.link_state != com_rs::LinkState::Connected {
        return Err(format!("Wi-Fi link is {:?}.", status.link_state));
    }
    if status.ipv4.addr == [0, 0, 0, 0] {
        return Err("Joined a network but no\nDHCP lease yet.".to_string());
    }
    Ok(())
}

fn drive_link(
    app: &mut App,
    cmd_tx: &Sender<Cmd>,
    _event_rx: &Receiver<Event>,
    modals_xns: &xous_names::XousNames,
) {
    let modals = match modals::Modals::new(modals_xns) {
        Ok(m) => m,
        Err(e) => {
            app.screen = Screen::Linked { kind: LinkedKind::Failure };
            app.last_status = format!("Modals init failed:\n{:?}", e);
            return;
        }
    };

    let default_name = next_attempt_device_name();
    let device_name =
        match modals.alert_builder("Device name?").field(Some(default_name.clone()), None).build() {
            Ok(payloads) => {
                let trimmed = payloads.first().as_str().trim().to_string();
                if trimmed.is_empty() { default_name } else { trimmed }
            }
            Err(e) => {
                app.screen = Screen::Linked { kind: LinkedKind::Failure };
                app.last_status = format!("device name modal:\n{:?}", e);
                return;
            }
        };

    app.screen = Screen::Linking;
    app.linking_in_progress = true;
    app.render().ok();

    if let Err(e) = cmd_tx.send_blocking(Cmd::LinkDevice { device_name }) {
        app.screen = Screen::Linked { kind: LinkedKind::Failure };
        app.last_status = format!("Cmd::LinkDevice send:\n{:?}", e);
        app.linking_in_progress = false;
        return;
    }
}
