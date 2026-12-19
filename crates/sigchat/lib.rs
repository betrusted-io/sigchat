pub mod api;

pub use api::*;
use chat::Chat;
use locales::t;
use modals::Modals;

pub const SIGCHAT_ACCOUNT: &str = "sigchat.account";
pub const SIGCHAT_DIALOGUE: &str = "sigchat.dialogue";

fn no_first_yes_no_labels() -> [&'static str; 2] {
    [t!("sigchat.no", locales::LANG), t!("sigchat.yes", locales::LANG)]
}

pub struct SigChat<'a> {
    chat: &'a Chat,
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
            modals: modals,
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

    pub fn link_error(&self) {
        self.chat.set_busy_state(false);
        self.modals
            .show_notification(t!("sigchat.account.link.fail", locales::LANG), None)
            .expect("notification failed");
        if self.yes_no_modal(t!("sigchat.account.delete.confirm", locales::LANG)) {
            pddb::Pddb::new().delete_dict(SIGCHAT_ACCOUNT, None).unwrap_or_else(|e| {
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
