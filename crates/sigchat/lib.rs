mod account;
pub mod api;
mod manager;

use crate::account::{Account, ServiceEnvironment, DEFAULT_HOST};
use crate::manager::{Config, Manager, TrustMode};
pub use api::*;
use chat::Chat;
use locales::t;
use modals::Modals;
use std::io::{Error, ErrorKind};
use tls::Tls;
use url::{Host, Url};

/// PDDB Dict for sigchat keys. `pub`, not `const`-private: the R7
/// wipe (`crates/sigchat/main.rs`, `finish_wipe_and_quit`) deletes
/// both dicts by name from the bin crate, which cannot see a private
/// `const` in this lib crate even though they share one Cargo
/// package (lib.rs and main.rs are separate compilation units).
pub const SIGCHAT_ACCOUNT: &str = "sigchat.account";
pub const SIGCHAT_DIALOGUE: &str = "sigchat.dialogue";

const WIFI_TIMEOUT: u32 = 10; // seconds

/// The `SigChat::confirm_no_first` modal's list, in order. A free
/// function (not a method) so it is unit-testable without
/// constructing a `SigChat`, mirroring `account_menu_labels` in
/// main.rs. Pins the No-first ordering ISSUES r7 row 29 requires:
/// a gam radio modal cannot be cancelled, only committed, and a
/// dropped or duplicated keypress is a documented failure mode on
/// this rig, so the destructive answer must never be the row a lost
/// keystroke lands on.
fn no_first_yes_no_labels() -> [&'static str; 2] {
    [t!("sigchat.no", locales::LANG), t!("sigchat.yes", locales::LANG)]
}

#[cfg(not(target_os = "xous"))]
pub const HOSTED_MODE: bool = true;
#[cfg(target_os = "xous")]
pub const HOSTED_MODE: bool = false;

//#[derive(Debug)]
pub struct SigChat<'a> {
    chat: &'a Chat,
    manager: Option<Manager>,
    netmgr: net::NetManager,
    modals: Modals,
}
impl<'a> SigChat<'a> {
    pub fn new(chat: &Chat) -> SigChat {
        let xns = xous_names::XousNames::new().unwrap();
        let modals = Modals::new(&xns).expect("can't connect to Modals server");
        let pddb = pddb::Pddb::new();
        pddb.try_mount();
        SigChat {
            chat: chat,
            manager: match Account::read(SIGCHAT_ACCOUNT) {
                Ok(account) => Some(Manager::new(account, TrustMode::OnFirstUse)),
                Err(_) => None,
            },
            netmgr: net::NetManager::new(),
            modals: modals,
        }
    }

    /// Connect to the Signal servers
    ///
    /// The process first waits for an active WiFi connection, and then
    /// initiates a Signal Account Manager with the Signal Account struct stored
    /// in the pddb (or kicks off the Account setup process otherwise). The
    /// Account Manager orchestrates the interaction with the Signal host server.
    ///
    /// # Returns
    /// true on a successful connection to a Signal Account/Server
    ///
    pub fn connect(&mut self) -> Result<bool, Error> {
        log::info!("Attempting connect to Signal server");
        if self.wifi() {
            if self.manager.is_none() {
                log::info!("Setting up Signal Account Manager");
                let account = match Account::read(SIGCHAT_ACCOUNT) {
                    Ok(account) => account,
                    Err(_) => self.account_setup()?,
                };
                self.chat
                    .set_status_text(t!("sigchat.status.connecting", locales::LANG));
                self.chat.set_busy_state(true);
                self.manager = Some(Manager::new(account, TrustMode::OnFirstUse));
                self.chat.set_busy_state(false);
            }
            if self.manager.is_some() {
                log::info!("Signal Account Manager OK");
                self.chat
                    .set_status_text(t!("sigchat.status.online", locales::LANG));
                Ok(true)
            } else {
                log::info!("failed to setup Signal Account Manager");
                self.chat
                    .set_status_text(t!("sigchat.status.offline", locales::LANG));
                Ok(false)
            }
        } else {
            self.modals
                .show_notification(t!("sigchat.wifi.warning", locales::LANG), None)
                .expect("notification failed");
            Ok(false)
        }
    }

    /// Setup a Signal Account via Registration or Linking,
    /// or abort setup and read existing chat Dialogues in pddb
    ///
    /// The user can choose to:
    /// 1. Link to an existing Signal Account
    /// 2. Register a new Signal Account
    /// 3. Abort account setup to read existing Signal Dialogues stored in the pddb
    /// The online options involve nominating the Signal host server,
    /// and probing the host for trusted tlls Certificate Authorities.
    ///
    /// # Returns
    /// Account struct stored in pddb
    ///
    fn account_setup(&mut self) -> Result<Account, Error> {
        log::info!("Attempting to setup a Signal Account");
        let service_environment = ServiceEnvironment::Staging;
        self.modals
            .add_list_item(t!("sigchat.account.link", locales::LANG))
            .expect("failed add list item");
        self.modals
            .add_list_item(t!("sigchat.account.register", locales::LANG))
            .expect("failed add list item");
        self.modals
            .add_list_item(t!("sigchat.account.offline", locales::LANG))
            .expect("failed add list item");
        self.modals
            .get_radiobutton(t!("sigchat.account.title", locales::LANG))
            .expect("failed radiobutton modal");
        match self.modals.get_radio_index() {
            Ok(index) => match index {
                0 => {
                    let host = self.host_modal();
                    let config = Config::new(host, service_environment);
                    match self.probe_host(config.url()) {
                        true => Ok(self.account_link(&config)?),
                        false => Err(Error::new(
                            ErrorKind::Other,
                            "failed to trust host certificate",
                        )),
                    }
                }
                1 => {
                    let host = self.host_modal();
                    let config = Config::new(host, service_environment);
                    match self.probe_host(config.url()) {
                        true => Ok(self.account_register(&config)?),
                        false => Err(Error::new(
                            ErrorKind::Other,
                            "failed to trust host certificate",
                        )),
                    }
                }
                2 => {
                    log::info!("account setup aborted");
                    Err(Error::new(ErrorKind::Other, "account setup aborted"))
                }
                _ => {
                    log::warn!("invalid index");
                    Err(Error::new(ErrorKind::Other, "invalid radio index"))
                }
            },
            Err(e) => {
                log::warn!("failed to present account setup radio buttons: {:?}", e);
                Err(Error::new(
                    ErrorKind::Other,
                    "failed to present account setup radio buttons",
                ))
            }
        }
    }

    /// Prompt for a host name from the user
    ///
    /// # Returns
    ///
    /// the host provided by the user
    ///
    fn host_modal(&self) -> Host {
        let mut host = None;
        while host.is_none() {
            host = match self
                .modals
                .alert_builder(t!("sigchat.account.host.name", locales::LANG))
                .field(Some(DEFAULT_HOST.to_string()), None)
                .build()
            {
                Ok(text) => match Host::parse(&text.content()[0].content.to_string()) {
                    Ok(host) => match host {
                        Host::Domain(..) => Some(host),
                        _ => {
                            self.modals
                                .show_notification(t!("sigchat.host.invalid", locales::LANG), None)
                                .expect("notification failed");
                            None
                        }
                    },
                    Err(_) => {
                        self.modals
                            .show_notification(t!("sigchat.host.invalid", locales::LANG), None)
                            .expect("notification failed");
                        None
                    }
                },
                _ => Host::parse(DEFAULT_HOST).ok(),
            }
        }
        host.unwrap()
    }

    /// Probe host for tls Certificate Authority chain of trust
    ///
    /// # Arguments
    /// * `host` - the dns name or ip address of a Signal server
    ///
    /// # Returns
    /// true if at least 1 Certificate Authority is trusted
    ///
    fn probe_host(&self, url: &Url) -> bool {
        self.chat
            .set_status_text(t!("sigchat.status.probing", locales::LANG));
        self.chat.set_busy_state(true);
        let tls = Tls::new();
        if tls.accessible(url.host_str().unwrap(), true) {
            self.chat.set_busy_state(false);
            true
        } else {
            self.modals
                .show_notification(t!("sigchat.account.abort", locales::LANG), None)
                .expect("abort failed");
            self.chat.set_busy_state(false);
            false
        }
    }

    /// Link this device to an existing Signal Account
    ///
    /// Signal allows to link additional devices to your primary device (e.g. Signal-Android).
    /// Note that currently Signal allows up to three linked devices per primary.
    ///
    /// The user must provide a name for the current device before the Link process
    /// commences - culminating by presenting a qr-code to be scanned by the primary device.
    ///
    /// # Arguments
    /// * `config` - Signal configuration - host server and Live/Staging environment
    ///
    /// # Returns
    /// Account struct stored in pddb
    ///
    pub fn account_link(&mut self, config: &Config) -> Result<Account, Error> {
        log::info!("Attempting to Link to an existing Signal Account");
        self.chat
            .set_status_text(t!("sigchat.status.initializing", locales::LANG));
        self.chat.set_busy_state(true);
        match Account::new(SIGCHAT_ACCOUNT, config.host(), config.service_environment()) {
            Ok(account) => {
                let mut manager = Manager::new(account, TrustMode::OnFirstUse);
                let name = self.name_modal(
                    DEFAULT_DEVICE_NAME,
                    t!("sigchat.account.link.name", locales::LANG),
                );
                self.chat
                    .set_status_text(t!("sigchat.status.connecting", locales::LANG));
                self.chat.set_busy_state(true);
                match manager.link(&name) {
                    Ok(true) => {
                        log::info!("Linked Signal Account");
                        self.chat.set_busy_state(false);
                        Ok(Account::read(SIGCHAT_ACCOUNT)?)
                    }
                    // Link failure detail arrives asynchronously as
                    // the worker's Event::LinkError, handled through
                    // link_error() below; this synchronous path only
                    // reports that no link was established here.
                    _ => {
                        self.chat.set_busy_state(false);
                        Err(Error::new(ErrorKind::Other, "link did not complete"))
                    }
                }
            }
            Err(e) => {
                log::warn!(
                    "failed to create new Account in pddb:{} : {e}",
                    SIGCHAT_ACCOUNT
                );
                self.modals
                    .show_notification(t!("sigchat.account.failed", locales::LANG), None)
                    .expect("notification failed");
                Err(Error::new(
                    ErrorKind::Other,
                    "failed to create new Account in pddb",
                ))
            }
        }
    }

    /// Prompt a name from the user
    ///
    /// # Arguments
    /// * `default_name` - A name suggested to the user
    /// * `prompt` - A prompt to explain what is being requested
    ///
    /// # Returns
    /// the name provided by the user
    ///
    fn name_modal(&self, default_name: &str, prompt: &str) -> String {
        match self
            .modals
            .alert_builder(prompt)
            .field(Some(default_name.to_string()), None)
            .build()
        {
            Ok(text) => text.content()[0].content.to_string(),
            _ => default_name.to_string(),
        }
    }

    /// Register a new Signal Account with this as the primary device.
    ///
    /// A Signal Account requires a phone number to receive SMS or incoming calls for registration & validation.
    /// The phone number must include the country calling code, i.e. the number must start with a "+" sign.
    /// Warning: this will disable the authentication of your phone as a primary device.
    ///
    /// # Arguments
    ///
    /// * `config` - Signal configuration - host server and Live/Staging environment
    ///
    pub fn account_register(&mut self, config: &Config) -> Result<Account, Error> {
        log::info!("Attempting to Register a new Signal Account");
        self.modals
            .show_notification(&"sorry - registration is not implemented yet", None)
            .expect("notification failed");
        match self.number_modal() {
            Ok(number) => {
                log::info!("registration phone number = {:?}", number);
                match Account::new(SIGCHAT_ACCOUNT, config.host(), config.service_environment()) {
                    Ok(mut account) => match account.set_number(&number.to_string()) {
                        Ok(_number) => {
                            self.manager = Some(Manager::new(account, TrustMode::OnFirstUse));
                        }
                        Err(e) => log::warn!("failed to set Account number: {e}"),
                    },
                    Err(e) => log::warn!("failed to create new Account: {e}"),
                }
            }
            Err(e) => log::warn!("failed to get phone number: {e}"),
        }
        Err(Error::new(ErrorKind::Other, "not implmented"))
    }

    /// Attempts to obtain a phone number from the user.
    ///
    /// A Signal Account requires a phone number to receive SMS or incoming calls for registration & validation.
    /// The phone number must include the country calling code, i.e. the number must start with a "+" sign.
    ///
    #[allow(dead_code)]
    fn number_modal(&mut self) -> Result<String, Error> {
        let mut builder = self
            .modals
            .alert_builder(t!("sigchat.number.title", locales::LANG));
        let builder = builder.field(Some(t!("sigchat.number", locales::LANG).to_string()), None);
        match builder.build() {
            Ok(payloads) => {
                let number = payloads.content()[0].content.to_string();
                log::info!("registration phone number = {:?}", number);
                Ok(number)
            }
            Err(_) => Err(Error::from(ErrorKind::ConnectionRefused)),
        }
    }

    pub fn redraw(&self) {
        self.chat.redraw();
    }

    pub fn set_status_text(&self, msg: &str) {
        self.chat.set_status_text(msg);
    }

    pub fn set_status_idle_text(&self, msg: &str) {
        self.chat.set_status_idle_text(msg);
    }

    pub fn set_busy_state(&self, run: bool) {
        self.chat.set_busy_state(run);
    }

    /// Add one post to the current Dialogue. In-memory only; the app
    /// never sends DialogueSave (display-only usage, the presage
    /// store is the persistent copy).
    pub fn post_add(&self, author: &str, timestamp: u64, text: &str) {
        self.chat
            .post_add(author, timestamp, text, None)
            .unwrap_or_else(|e| log::warn!("post_add failed: {e:?}"));
    }

    /// Add one post with author chrome: `header` renders as a Bold
    /// line above the bubble, outside its border, in a TextView of
    /// its own (ISSUES r5 row 15). The header must come from the
    /// store's envelope-derived identity, never from the message
    /// body. `None` behaves exactly like `post_add`.
    pub fn post_add_with_header(&self, author: &str, timestamp: u64, text: &str, header: Option<&str>) {
        self.chat
            .post_add_with_header(author, timestamp, text, header, None)
            .unwrap_or_else(|e| log::warn!("post_add_with_header failed: {e:?}"));
    }

    /// Add one post with the full set of optional chrome: `header`
    /// (Bold, above the bubble) and `footer` (Regular, below it;
    /// ISSUES r6 row 20), or `center == true` for a centered,
    /// borderless, box-free system row instead of a bubble (ISSUES r6
    /// rows 21/22: a date separator or the message-request
    /// instruction bar). Header and footer must come from the store's
    /// envelope-derived identity or send-state data, never from the
    /// message body. `header == None && footer == None && center ==
    /// false` behaves exactly like `post_add`.
    pub fn post_add_full(
        &self,
        author: &str,
        timestamp: u64,
        text: &str,
        header: Option<&str>,
        footer: Option<&str>,
        center: bool,
    ) {
        self.chat
            .post_add_full(author, timestamp, text, header, footer, center, None)
            .unwrap_or_else(|e| log::warn!("post_add_full failed: {e:?}"));
    }

    /// Blocking notification modal.
    pub fn notify(&self, msg: &str) {
        self.modals.show_notification(msg, None).unwrap_or_else(|e| log::warn!("notify failed: {e:?}"));
    }

    /// Blocking notification modal with a QR code.
    pub fn notify_qr(&self, msg: &str, qr: &str) {
        self.modals.show_notification(msg, Some(qr)).unwrap_or_else(|e| log::warn!("notify_qr failed: {e:?}"));
    }

    /// Blocking yes/no radio modal. `Some(true)` for yes,
    /// `Some(false)` for no, `None` when the modal machinery itself
    /// failed. Callers must treat `None` as "do nothing", never as
    /// either answer (the message-request delete confirm acts on
    /// both real answers, so a machinery failure must not delete).
    pub fn confirm_yes_no(&self, query: &str) -> Option<bool> {
        if let Err(e) =
            self.modals.add_list(vec![t!("sigchat.yes", locales::LANG), t!("sigchat.no", locales::LANG)])
        {
            log::warn!("confirm_yes_no add_list failed: {e:?}");
            return None;
        }
        match self.modals.get_radiobutton(query) {
            Ok(response) => Some(response.as_str() == t!("sigchat.yes", locales::LANG)),
            Err(e) => {
                log::warn!("confirm_yes_no get_radiobutton failed: {e:?}");
                None
            }
        }
    }

    /// Blocking yes/no radio modal with **No listed first** (and
    /// therefore first in tab order). For destructive, irreversible
    /// actions only: `confirm_yes_no` above stays Yes-first for
    /// everything else. ISSUES r7 row 29's own safety note is why
    /// this exists as a separate method rather than a parameter on
    /// `confirm_yes_no`: a gam radio modal cannot be cancelled, only
    /// committed, and a dropped or duplicated keypress is a
    /// documented failure mode on this rig, so the destructive answer
    /// must never be the row a lost keystroke lands on. `Some(true)`
    /// for yes, `Some(false)` for no, `None` when the modal machinery
    /// itself failed; callers must treat `None` as "do nothing",
    /// never as either answer, same contract as `confirm_yes_no`.
    pub fn confirm_no_first(&self, query: &str) -> Option<bool> {
        let labels = no_first_yes_no_labels();
        if let Err(e) = self.modals.add_list(labels.to_vec()) {
            log::warn!("confirm_no_first add_list failed: {e:?}");
            return None;
        }
        match self.modals.get_radiobutton(query) {
            Ok(response) => Some(response.as_str() == t!("sigchat.yes", locales::LANG)),
            Err(e) => {
                log::warn!("confirm_no_first get_radiobutton failed: {e:?}");
                None
            }
        }
    }

    /// Ask the Chat UI server to end this app's process. Sends the
    /// libs/chat `ChatOp::Quit` opcode directly (there is no public
    /// `Chat::quit()` wrapper; `Chat::cid()` is public and this is
    /// the reachable path, per
    /// ignore/notes-r7-wipe-requirements.md section 3). libs/chat's
    /// main loop breaks on this message, then calls
    /// `xous::destroy_server` and `xous::terminate_process(0)`, which
    /// ends every OS thread in this process at once (the Chat UI
    /// thread, the worker, the event forwarder, the hold timer) with
    /// no drain of any in-flight operation.
    ///
    /// # Safety contract for callers
    ///
    /// Only call this once every step of a shutdown sequence is
    /// confirmed complete. There is no way back from a successful
    /// send: control does not return to the caller in that case
    /// because the process is gone. On a hosted build, or if the
    /// send itself fails, this function returns normally so a test
    /// can observe the failure instead of the process dying under
    /// it.
    pub fn quit(&self) {
        let cid = self.chat.cid();
        if let Err(e) =
            xous::send_message(cid, xous::Message::new_scalar(chat::ChatOp::Quit as usize, 0, 0, 0, 0))
        {
            log::warn!("SigChat::quit send failed: {:?}", e);
        }
    }

    /// Blocking radio-list modal. Returns the chosen index, or None
    /// if the modal machinery failed.
    pub fn radio(&self, title: &str, items: &[String]) -> Option<usize> {
        for item in items {
            if let Err(e) = self.modals.add_list_item(item) {
                log::warn!("radio add_list_item failed: {e:?}");
                return None;
            }
        }
        if let Err(e) = self.modals.get_radiobutton(title) {
            log::warn!("radio get_radiobutton failed: {e:?}");
            return None;
        }
        self.modals.get_radio_index().ok()
    }

    /// The device-name prompt from the link ceremony.
    pub fn device_name_modal(&self) -> String {
        self.name_modal(DEFAULT_DEVICE_NAME, t!("sigchat.account.link.name", locales::LANG))
    }

    /// Set the glyph style and framing of Dialogue posts: bubbles for
    /// threads, full-width borderless rows for the boot log and the
    /// conversation overview.
    pub fn set_post_style(&self, style: chat::GlyphStyle, bubbles: bool) {
        self.chat
            .set_post_style(style, bubbles)
            .unwrap_or_else(|e| log::warn!("set_post_style failed: {e:?}"));
    }

    /// Right-align an author's bubbles in the current Dialogue,
    /// the local user's own messages in practice.
    pub fn author_right_align(&self, author: &str) {
        self.chat
            .author_flags_set(author, chat::EnumSet::only(chat::AuthorFlag::Right))
            .unwrap_or_else(|e| log::warn!("set_author_flags failed: {e:?}"));
    }

    /// Blocking single-field text modal. `None` when the modal
    /// machinery failed; the empty string when the user submitted
    /// nothing.
    pub fn text_modal(&self, prompt: &str, default: Option<&str>) -> Option<String> {
        match self.modals.alert_builder(prompt).field(default.map(|d| d.to_string()), None).build() {
            Ok(text) => Some(text.content()[0].content.to_string()),
            Err(e) => {
                log::warn!("text_modal failed: {e:?}");
                None
            }
        }
    }

    pub fn dialogue_set(&self, room_alias: Option<&str>) {
        self.chat
            .dialogue_set(SIGCHAT_DIALOGUE, room_alias)
            .expect("failed to set dialogue");
    }

    pub fn help(&self) {
        self.chat.help();
    }

    /// Returns true if wifi is connected
    ///
    /// If wifi is not connected then a modal offers to "Connect to wifi?"
    /// and tries for 10 seconds before representing.
    ///
    /// # Returns
    /// true when wifi is connected
    ///
    pub fn wifi(&self) -> bool {
        if HOSTED_MODE {
            return true;
        }

        if let Some(conf) = self.netmgr.get_ipv4_config() {
            if conf.dhcp == com_rs::DhcpState::Bound {
                return true;
            }
        }

        while self.wifi_try_modal() {
            self.netmgr.connection_manager_wifi_on_and_run().unwrap();
            self.modals
                .start_progress("Connecting ...", 0, 10, 0)
                .expect("no progress bar");
            let tt = ticktimer_server::Ticktimer::new().unwrap();
            for wait in 0..WIFI_TIMEOUT {
                tt.sleep_ms(1000).unwrap();
                self.modals
                    .update_progress(wait)
                    .expect("no progress update");
                if let Some(conf) = self.netmgr.get_ipv4_config() {
                    if conf.dhcp == com_rs::DhcpState::Bound {
                        self.modals
                            .finish_progress()
                            .expect("failed progress finish");
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Returns true if "Connect to WiFi?" yes option is chosen
    ///
    fn wifi_try_modal(&self) -> bool {
        self.modals.add_list_item("yes").expect("failed radio yes");
        self.modals.add_list_item("no").expect("failed radio no");
        self.modals
            .get_radiobutton("Connect to WiFi?")
            .expect("failed radiobutton modal");
        match self.modals.get_radio_index() {
            Ok(button) => button == 0,
            _ => false,
        }
    }

    /// Handle the worker's Event::LinkError: clear the busy state,
    /// notify the user that linking failed, and offer to delete the
    /// stored account so the next link attempt starts clean.
    pub fn link_error(&self) {
        self.chat.set_busy_state(false);
        self.modals
            .show_notification(t!("sigchat.account.link.fail", locales::LANG), None)
            .expect("notification failed");
        if self.yes_no_modal(t!("sigchat.account.delete.confirm", locales::LANG)) {
            Account::delete(SIGCHAT_ACCOUNT).unwrap_or_else(|e| {
                log::warn!("failed to delete unregistered account from pddb: {e}")
            });
        }
    }

    /// Returns true if "Yes" option is chosen
    ///
    fn yes_no_modal(&self, query: &str) -> bool {
        self.modals
            .add_list(vec![t!("sigchat.yes", locales::LANG), t!("sigchat.no", locales::LANG)])
            .expect("couldn't build confirmation dialog");
        match self.modals.get_radiobutton(query) {
            Ok(response) => {
                if &response == t!("sigchat.yes", locales::LANG) {
                    true
                } else {
                    false
                }
            }
            _ => {
                log::error!("get yes/no failed");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_first_yes_no_labels_lists_no_before_yes() {
        // ISSUES r7 row 29's safety requirement, pinned: a dropped or
        // duplicated keypress on this rig is a documented failure
        // mode, and a gam radio modal cannot be cancelled, only
        // committed, so the destructive "Wipe and quit" confirm must
        // never list Yes first.
        assert_eq!(no_first_yes_no_labels(), ["No", "Yes"]);
    }

    #[test]
    fn no_first_yes_no_labels_are_not_the_yes_first_order() {
        // Guards against the two confirm helpers silently drifting
        // onto the same list: confirm_yes_no (everywhere else) stays
        // Yes-first, confirm_no_first (destructive actions only)
        // must not.
        let no_first = no_first_yes_no_labels();
        let yes_first = [t!("sigchat.yes", locales::LANG), t!("sigchat.no", locales::LANG)];
        assert_ne!(no_first[0], yes_first[0]);
    }
}
