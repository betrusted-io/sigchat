#[derive(Debug, Clone)]
pub enum Cmd {
    Hello,

    GetWhoami,

    LinkDevice { device_name: String },

    LinkCancel,

    StartReceive,

    SendMessage { recipient: String, body: String, timestamp: u64 },

    GetAccountInfo,

    SyncContacts,

    Logout,

    ResolveUsername(String),

    Shutdown,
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
            phone: data.phone_number.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    Pong,

    Whoami(Result<String, String>),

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

    ContactResolved {
        aci_uuid: presage::libsignal_service::prelude::Uuid,
        name: String,
    },

    SyncComplete,

    SyncError(String),

    LoggedOut,

    SignalAuthExpired(String),

    UsernameResolveResult {
        username: String,
        result: Result<Option<presage::libsignal_service::prelude::Uuid>, String>,
    },

    ShuttingDown,
}
