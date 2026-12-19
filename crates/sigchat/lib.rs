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

pub const SIGCHAT_ACCOUNT: &str = "sigchat.account";
pub const SIGCHAT_DIALOGUE: &str = "sigchat.dialogue";

const WIFI_TIMEOUT: u32 = 10;

fn no_first_yes_no_labels() -> [&'static str; 2] {
    [t!("sigchat.no", locales::LANG), t!("sigchat.yes", locales::LANG)]
}

#[cfg(not(target_os = "xous"))]
pub const HOSTED_MODE: bool = true;
#[cfg(target_os = "xous")]
pub const HOSTED_MODE: bool = false;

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

    pub fn post_add(&self, author: &str, timestamp: u64, text: &str) {
        self.chat
            .post_add(author, timestamp, text, None)
            .unwrap_or_else(|e| log::warn!("post_add failed: {e:?}"));
    }

    pub fn post_add_with_header(&self, author: &str, timestamp: u64, text: &str, header: Option<&str>) {
        self.chat
            .post_add_with_header(author, timestamp, text, header, None)
            .unwrap_or_else(|e| log::warn!("post_add_with_header failed: {e:?}"));
    }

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

    pub fn notify(&self, msg: &str) {
        self.modals.show_notification(msg, None).unwrap_or_else(|e| log::warn!("notify failed: {e:?}"));
    }

    pub fn notify_qr(&self, msg: &str, qr: &str) {
        self.modals.show_notification(msg, Some(qr)).unwrap_or_else(|e| log::warn!("notify_qr failed: {e:?}"));
    }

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

    pub fn quit(&self) {
        let cid = self.chat.cid();
        if let Err(e) =
            xous::send_message(cid, xous::Message::new_scalar(chat::ChatOp::Quit as usize, 0, 0, 0, 0))
        {
            log::warn!("SigChat::quit send failed: {:?}", e);
        }
    }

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

    pub fn device_name_modal(&self) -> String {
        self.name_modal(DEFAULT_DEVICE_NAME, t!("sigchat.account.link.name", locales::LANG))
    }

    pub fn set_post_style(&self, style: chat::GlyphStyle, bubbles: bool) {
        self.chat
            .set_post_style(style, bubbles)
            .unwrap_or_else(|e| log::warn!("set_post_style failed: {e:?}"));
    }

    pub fn author_right_align(&self, author: &str) {
        self.chat
            .author_flags_set(author, chat::EnumSet::only(chat::AuthorFlag::Right))
            .unwrap_or_else(|e| log::warn!("set_author_flags failed: {e:?}"));
    }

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
        assert_eq!(no_first_yes_no_labels(), ["No", "Yes"]);
    }

    #[test]
    fn no_first_yes_no_labels_are_not_the_yes_first_order() {
        let no_first = no_first_yes_no_labels();
        let yes_first = [t!("sigchat.yes", locales::LANG), t!("sigchat.no", locales::LANG)];
        assert_ne!(no_first[0], yes_first[0]);
    }
}
