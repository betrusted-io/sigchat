mod config;
mod group_permission;
pub mod libsignal;
mod link_state;
mod signal_ws;
mod trust_mode;

use crate::Account;
pub use config::Config;
use group_permission::GroupPermission;
use link_state::LinkState;
use locales::t;
use modals::Modals;
use signal_ws::SignalWS;
use std::io::{Error, ErrorKind};
use std::time::Duration;
pub use trust_mode::TrustMode;
use tungstenite::Message;

#[allow(dead_code)]
pub struct Manager {
    account: Account,
    config: Config,
    trust_mode: TrustMode,
    websocket: Option<SignalWS>,
    log_verbose: bool,
    log_scrub: bool,
    log_send: bool,
}

impl Manager {
    pub fn new(account: Account, trust_mode: TrustMode) -> Manager {
        let config = Config::new(
            account.host().clone(),
            account.service_environment().clone(),
        );
        Manager {
            account,
            config,
            trust_mode,
            websocket: None,
            log_verbose: false,
            log_scrub: false,
            log_send: false,
        }
    }

    #[allow(dead_code)]
    pub fn register(&mut self, _voice: bool, _captcha: Option<&str>) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn verify(_verification_code: &str, _pin: Option<&str>) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn unregister(_delete_account: bool) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn update_account(_name: &str) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn update_configuration(
        _read_receipts: bool,
        _unidentified_delivery_indicators: bool,
        _typing_indicators: bool,
        _link_previews: bool,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn set_pin(_registration_lock_pin: &str) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn remove_pin() -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn link(&mut self, name: &str) -> Result<bool, Error> {
        let link_err = Error::new(ErrorKind::Other, "failed to link device");
        let mut host = self.config.url().clone();
        match SignalWS::new_provision(&mut host) {
            Ok(mut ws) => {
                log::info!("provisioning websocket established to {host}");
                let result = match ws.read(Some(Duration::from_millis(5000))) {
                    Ok(Message::Binary(uuid)) => {
                        log::info!("received Provisioning UUID message from host");
                        let uuid = libsignal::ProvisioningUuid::decode(uuid).id.clone();
                        let identity_key_pair = libsignal::generate_identity_key_pair();
                        let pub_key = identity_key_pair.djb_identity_key.key.clone();
                        match url::Url::parse_with_params(
                            "sgnl://linkdevice",
                            &[("uuid", &uuid.as_str()), ("pub_key", &pub_key.as_str())],
                        ) {
                            Ok(device_link_uri) => {
                                log::info!("device_link_uri: {device_link_uri}");
                                let xns = xous_names::XousNames::new().unwrap();
                                let modals =
                                    Modals::new(&xns).expect("can't connect to Modals server");
                                modals
                                    .show_notification(
                                        t!("sigchat.account.link.scan", locales::LANG),
                                        Some(device_link_uri.as_str()),
                                    )
                                    .expect("qrcode failed");
                                match ws.read(Some(Duration::from_millis(5000))) {
                                    Ok(Message::Binary(registration)) => {
                                        log::info!("Registration message received from host");
                                        match self.account.link(
                                            name,
                                            libsignal::ProvisionMessage::decode(
                                                identity_key_pair,
                                                registration,
                                            ),
                                        ) {
                                            Ok(result) => Ok(result),
                                            Err(e) => {
                                                log::warn!("linking error: {e}");
                                                Ok(false)
                                            }
                                        }
                                    }
                                    Ok(_) => {
                                        log::warn!("unexpected Provisioning msg");
                                        Err(link_err)
                                    }
                                    Err(e) => {
                                        log::warn!("{e}");
                                        Err(link_err)
                                    }
                                }
                            }
                            Err(e) => {
                                log::info!("{}", format!("{e}"));
                                Err(link_err)
                            }
                        }
                    }
                    Ok(_) => {
                        log::warn!("unexpected Provisioning msg.");
                        Err(link_err)
                    }
                    Err(e) => {
                        log::warn!("{e}");
                        Err(link_err)
                    }
                };
                ws.close();
                result
            }
            Err(e) => {
                log::info!("failed to connect to server: {}", e);
                Err(e)
            }
        }
    }

    #[allow(dead_code)]
    pub fn add_device(_uri: &str) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn list_devices() -> Result<Vec<String>, Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn remove_device(_device_id: &str) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn get_user_status(_recipient: Vec<&str>) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn send(
        _recipient: Vec<&str>,
        _note_to_self: bool,
        _group_id: Vec<&str>,
        _message: Option<&str>,
        _attachments: Vec<&str>,
        _sticker: Option<&str>,
        _mention: Option<&str>,
        _text_style: Option<&str>,
        _quote_timestamp: Option<u64>,
        _quote_author: Option<&str>,
        _quote_message: Option<&str>,
        _quote_mention: Vec<&str>,
        _quote_text_style: Option<&str>,
        _preview_url: Option<&str>,
        _preview_title: Option<&str>,
        _preview_description: Option<&str>,
        _preview_image: Option<&str>,
        _story_timestamp: Option<u64>,
        _story_author: Option<&str>,
        _end_session: bool,
        _edit_timestamp: Option<u64>,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn send_payment_notification(
        _recipient: &str,
        _receipt: &str,
        _note: &str,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn send_reaction(
        _recipient: Vec<&str>,
        _group_id: Vec<&str>,
        _emoji: &str,
        _target_author: &str,
        _target_timestamp: u64,
        _remove: bool,
        _story: bool,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn send_receipt(
        _recipient: &str,
        _target_timestamp: Vec<u64>,
        _receipt_type: &str,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn send_typing(
        _recipient: Vec<&str>,
        _group_id: Vec<&str>,
        _stop: bool,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn remote_delete(
        _recipient: Vec<&str>,
        _group_id: Vec<&str>,
        _target_timestamp: u64,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn receive(
        _timeout: f64,
        _max_messages: u16,
        _ignore_attachments: bool,
        _ignore_stories: bool,
        _send_read_receipts: bool,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn join_group(_uri: &str) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn update_group(
        _group_id: Option<&str>,
        _name: Option<&str>,
        _description: Option<&str>,
        _avatar: Option<&str>,
        _member: Vec<&str>,
        _remove_member: Vec<&str>,
        _admin: Vec<&str>,
        _remove_admin: Vec<&str>,
        _ban: Vec<&str>,
        _unban: Vec<&str>,
        _reset_link: bool,
        _link: Option<LinkState>,
        _set_permission_add_member: Option<GroupPermission>,
        _set_permission_edit_details: Option<GroupPermission>,
        _set_permission_send_messages: Option<GroupPermission>,
        _expiration: Option<u32>,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn quit_group(_group_id: &str, _delete: bool) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn list_groups(_detailed: bool, _group_id: Vec<&str>) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn list_contacts(
        _recipient: &str,
        _all_recipients: bool,
        _blocked: bool,
        _name: &str,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn list_identities(_number: &str) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn trust(
        _recipient: &str,
        _trust_all_known_keys: bool,
        _verified_safety_number: Option<&str>,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn update_profile(
        _given_name: Option<&str>,
        _family_name: Option<&str>,
        _about: Option<&str>,
        _about_emoji: Option<&str>,
        _avatar: Option<&str>,
        _remove_avatar: bool,
        _mobile_coin_address: Option<&str>,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn update_contact(
        _given_name: Option<&str>,
        _family_name: Option<&str>,
        _expiration: Option<u32>,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn remove_contact(
        _number: &str,
        _forget: bool,
        _block: bool,
        _contacts: Vec<&str>,
        _group_ids: Vec<&str>,
    ) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn unblock(_contacts: Vec<&str>, _group_ids: Vec<&str>) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn send_contacts() -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn send_sync_request() -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn upload_sticker_pack(_path: &str) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn list_sticker_packs() -> Result<Vec<String>, Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn add_sticker_pack(_uri: &str) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn get_attachment(_recipient: Option<&str>, _group_id: Option<&str>) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn submit_rate_limit_challenge(_challenge: &str, _captcha: &str) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn log_config(_verbose: bool, _scrub: bool, _send_log: bool) -> Result<(), Error> {
        todo!();
    }

    #[allow(dead_code)]
    pub fn trust_mode_set(&mut self, trust_mode: TrustMode) {
        self.trust_mode = trust_mode;
    }

    #[allow(dead_code)]
    pub fn version() -> Result<String, Error> {
        todo!();
    }
}
