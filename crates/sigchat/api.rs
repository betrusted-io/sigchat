#[allow(dead_code)]
pub(crate) const SERVER_NAME_SIGCHAT: &str = "_Signal chat_";
pub(crate) const DEFAULT_DEVICE_NAME: &str = "xous";

#[derive(Debug, num_derive::FromPrimitive, num_derive::ToPrimitive)]
pub enum SigchatOp {
    Event = 0,
    Menu,
    Post,
    WorkerEvent,
    Rawkeys,
    Quit,
    HoldExpired,
    ClockSet,
}

#[derive(Debug, num_derive::FromPrimitive, num_derive::ToPrimitive)]
pub enum MenuOp {
    Noop,
    Threads,
    Link,
    Help,
}

#[allow(dead_code)]
pub struct Msg {
    pub type_: String,
    pub body: Option<String>,
    pub sender: Option<String>,
    pub ts: Option<u64>,
}
