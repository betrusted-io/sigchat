use presage::libsignal_service::prelude::phonenumber::PhoneNumber;

#[derive(Debug, Clone)]
pub enum Cmd {
    LinkDevice { device_name: String },

    StartReceive,

    SendMessage { recipient: String, body: String, timestamp: u64 },

    GetAccountInfo,

    Logout,

    ResolveUsername(String),
}

#[derive(Debug, Clone)]
pub struct AccountInfoData {
    pub device_name: String,
    pub aci: String,
    pub phone: String,
}

impl AccountInfoData {
    pub(crate) fn from_manager(
        manager: &presage::Manager<presage_store_pddb::PddbStore, presage::manager::Registered>,
    ) -> Self {
        let data = manager.registration_data();
        Self {
            device_name: data.device_name.clone().unwrap_or_default(),
            aci: data.service_ids.aci.to_string(),
            phone: plain_number(&data.phone_number),
        }
    }
}

pub(crate) fn plain_number(number: &PhoneNumber) -> String {
    format!("+{}{}", number.code().value(), number.national())
}

#[derive(Debug, Clone)]
pub enum Event {
    LinkUrl(String),

    LinkComplete {
        device_name: String,
        aci: String,
        phone: String,
    },

    LinkError(String),

    StaleStoreDetected,

    AccountInfo(Result<Option<AccountInfoData>, String>),

    ReceiveStarted,

    Message {
        sender: String,
        sender_phone: Option<String>,
        sender_name: Option<String>,
        body: String,
        timestamp: u64,
        group_master_key: Option<Vec<u8>>,
        group_title: Option<String>,
        outgoing: bool,
    },

    ReceiveError(String),

    SendComplete {
        timestamp: u64,
    },

    DeliveryReceipt {
        timestamps: Vec<u64>,
        sender: String,
    },

    SendError {
        reason: String,
        timestamp: Option<u64>,
    },

    SendUnconfirmed {
        timestamp: u64,
    },

    ContactResolved {
        aci_uuid: presage::libsignal_service::prelude::Uuid,
        name: String,
    },

    LoggedOut,

    SignalAuthExpired(String),

    UsernameResolveResult {
        username: String,
        result: Result<Option<presage::libsignal_service::prelude::Uuid>, String>,
    },
}

#[cfg(test)]
mod tests {
    use presage::libsignal_service::prelude::phonenumber;

    use super::plain_number;

    #[test]
    fn a_number_reads_as_the_crate_prints_it() {
        for text in ["+15555550100", "+390555550100"] {
            let number = phonenumber::parse(None, text).unwrap();
            assert_eq!(number.to_string(), text);
            assert_eq!(plain_number(&number), text);
        }
    }

    #[test]
    fn a_number_is_printed_without_the_table_of_countries() {
        let number = serde_json::json!({
            "code": { "value": 999, "source": "plus" },
            "national": { "value": 5550100 },
            "extension": null,
            "carrier": null,
        });
        assert_eq!(plain_number(&serde_json::from_value(number).unwrap()), "+9995550100");
    }
}
