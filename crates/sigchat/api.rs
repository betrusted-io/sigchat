#[allow(dead_code)]
pub(crate) const SERVER_NAME_SIGCHAT: &str = "_Signal chat_";
pub(crate) const DEFAULT_DEVICE_NAME: &str = "xous";

#[derive(Debug, num_derive::FromPrimitive, num_derive::ToPrimitive)]
pub enum SigchatOp {
    /// chat ui event
    Event = 0,
    /// menu item click
    Menu,
    /// chat ui user post
    Post,
    /// The worker-event forwarder thread woke us; drain the
    /// pending-events deque.
    WorkerEvent,
    /// chat ui keystroke
    Rawkeys,
    /// exit the application
    Quit,
    /// A hold-until-named deadline fired (ISSUES r5 row 14): the
    /// xas-hold-timer thread pokes this so the main loop flushes any
    /// held inbound messages whose deadline has passed. Appended
    /// after Quit; never renumber the existing discriminants.
    HoldExpired,
}

#[derive(Debug, num_derive::FromPrimitive, num_derive::ToPrimitive)]
pub enum MenuOp {
    Noop,
    /// open the conversation picker
    Threads,
    /// start the device-link ceremony
    Link,
    /// show the chat navigation help
    Help,
}

#[allow(dead_code)]
pub struct Msg {
    pub type_: String,
    pub body: Option<String>,
    pub sender: Option<String>,
    pub ts: Option<u64>,
}
