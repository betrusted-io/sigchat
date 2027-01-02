#[allow(dead_code)]
pub(crate) const SERVER_NAME_SIGCHAT: &str = "_Signal chat_";

#[derive(Debug, num_derive::FromPrimitive, num_derive::ToPrimitive)]
pub enum SigchatOp {
    Event = 0,
    Menu,
    Post,
    WorkerEvent,
    Rawkeys,
    HoldExpired,
    ClockSet,
}

#[derive(Debug, num_derive::FromPrimitive, num_derive::ToPrimitive)]
pub enum MenuOp {
    Noop,
    Threads,
    Link,
}
