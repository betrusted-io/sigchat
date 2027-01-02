mod cmd;
mod describe;
mod refusal;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use async_channel::{Receiver, Sender};
use async_executor::LocalExecutor;
pub use cmd::{Cmd, Event};
use futures_lite::future::block_on;
use presage::Manager;
use presage::libsignal_service::configuration::SignalServers;
use presage::libsignal_service::messagepipe::AckHandle;
use presage::libsignal_service::prelude::{MessageSenderError, ServiceError};
use presage::libsignal_service::transport;
use presage::manager::Registered;
use presage_store_pddb::{PddbStore, is_backend_error};
use refusal::RefusalWatch;
use xous_net_bridge::{SyncHttpClient, signal_production_roots};
pub use xous_net_bridge::{clock_ms, mark, mark_at};

const WORKER_THREAD: &str = "signal-worker";
const WORKER_STACK_BYTES: usize = 2 * 1024 * 1024;

const FAILURES_UNTIL_OFFLINE: u32 = 20;
const FAILURES_UNTIL_NO_NETWORK: u32 = 9;
const NETWORK_POLL: Duration = Duration::from_secs(1);
const MAX_RETRY_PAUSE_MS: f64 = if cfg!(test) { 2_300.0 } else { 30_000.0 };
const OFFLINE_RETRY_DELAY: Duration = Duration::from_secs(120);
const REFUSED_RETRY_DELAY: Duration = Duration::from_secs(600);
const MAX_RESTART_DELAY: Duration = Duration::from_secs(300);
const SESSION_WRITE_RETRY: Duration = Duration::from_secs(60);
const SEND_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 10 } else { 240 });
const UNANSWERED_MAX: usize = 30;
const FETCH_AGAIN: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });
const MAX_FETCH_AGAIN: Duration = Duration::from_secs(3600);
const QUEUE_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 8 } else { 60 });
const REPORT_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 20 } else { 300 });

const RECEIPT_TIMESTAMPS_MAX: usize = 100;

const NOT_LINKED: &str = "not linked yet";
const STOPPED: &str = "Signal has stopped, restart the device";
const NOT_CONNECTED: &str = "not connected to Signal, trying again";
const CONNECTION_ENDED: &str = "the connection ended, trying again";
const LOOKUP_FAILED: &str = "no answer from Signal, try again later";
const INVALID_USERNAME: &str = "this is not a valid username";
const NOT_AN_ACCOUNT: &str = "this is not an account identifier";
const SEND_FAILED: &str = "the message could not be sent";

pub fn run_signal_worker(
    store: PddbStore,
    network_up: fn() -> bool,
    cmd_rx: Receiver<Cmd>,
    event_tx: Sender<Event>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name(WORKER_THREAD.into())
        .stack_size(WORKER_STACK_BYTES)
        .spawn(move || {
            let http = SyncHttpClient::new(
                signal_production_roots(),
                format!("sigchat/{}", env!("CARGO_PKG_VERSION")),
            );
            worker_main(store, Arc::new(http), network_up, cmd_rx, event_tx)
        })
        .expect("spawn signal-worker thread")
}

fn worker_main(
    store: PddbStore,
    http: Arc<dyn transport::HttpClient + Send + Sync>,
    network_up: fn() -> bool,
    cmd_rx: Receiver<Cmd>,
    event_tx: Sender<Event>,
) {
    let executor: &'static LocalExecutor<'static> = Box::leak(Box::new(LocalExecutor::new()));

    transport::set_http_client(http);
    transport::set_task_spawner(Box::new(|task| {
        executor.spawn(task).detach();
    }));
    presage::set_executor(executor);

    let logged_out_tx = event_tx.clone();
    let logged_out = block_on(executor.run(async move {
        tracing::debug!("signal-worker: ready");

        let mut logged_out = false;
        let mut manager_ops: Option<Sender<WorkerOp>> = None;

        let mut cached_account_info: Option<crate::cmd::AccountInfoData> = None;

        log::info!("worker: attempting load_registered from PDDB");
        let mut linked_attempts = 0;
        loop {
            match Manager::load_registered(store.clone()).await {
                Ok(manager) => {
                    let info = crate::cmd::AccountInfoData::from_manager(&manager);
                    log::info!(
                        "worker: load_registered OK — device={} aci={} phone={}",
                        presage_store_pddb::log_private(&info.device_name),
                        presage_store_pddb::log_id(&info.aci),
                        presage_store_pddb::log_id(&info.phone)
                    );
                    cached_account_info = Some(info.clone());
                    let _ = event_tx
                        .send(Event::LinkComplete {
                            device_name: info.device_name,
                            aci: info.aci,
                            phone: info.phone,
                        })
                        .await;
                    manager_ops = Some(spawn_manager_task(
                        executor,
                        manager,
                        store.clone(),
                        network_up,
                        event_tx.clone(),
                    ));
                    break;
                }
                Err(presage::Error::NotYetRegisteredError) => {
                    log::info!("worker: load_registered: not registered yet (first boot)");
                    break;
                }
                Err(e) => {
                    linked_attempts += 1;
                    if linked_attempts >= 10 {
                        log::warn!("worker: load_registered gave up after 10 retries: {}", e);
                        break;
                    }
                    log::info!(
                        "worker: load_registered transient err (attempt {}/10): {}",
                        linked_attempts, e
                    );
                    futures_lite::future::yield_now().await;
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
            }
        }

        loop {
            match cmd_rx.recv().await {
                Ok(Cmd::LinkDevice { device_name }) => {
                    log::info!("worker: Cmd::LinkDevice received");
                    let has_state = match store.has_account_state() {
                        Ok(has_state) => has_state,
                        Err(e) => {
                            log::warn!("worker: link refused, the store cannot be read: {}", e);
                            let _ = event_tx.send(Event::LinkError(e.to_string())).await;
                            continue;
                        }
                    };
                    if has_state {
                        log::warn!("worker: link refused — store holds prior account state; wipe first");
                        if event_tx.send(Event::StaleStoreDetected).await.is_err() {
                            tracing::warn!(
                                "event channel dropped while sending StaleStoreDetected; shutting down"
                            );
                            break;
                        }
                        continue;
                    }
                    use futures::FutureExt;
                    use futures::pin_mut;

                    let link = handle_link_device(store.clone(), event_tx.clone(), device_name).fuse();
                    pin_mut!(link);

                    let outcome: Result<Manager<PddbStore, Registered>, ()> = 'race: loop {
                        futures::select_biased! {
                            result = link => break 'race result,
                            cmd = cmd_rx.recv().fuse() => match cmd {
                                Ok(Cmd::Logout) => {
                                    log::info!("worker: Logout during in-flight link");
                                    return true;
                                }
                                Ok(_other) => {
                                    log::warn!(
                                        "worker: cmd dropped during in-flight link (UI shouldn't send anything but Logout here)"
                                    );
                                }
                                Err(_) => {
                                    log::info!("worker: cmd channel closed during in-flight link");
                                    return false;
                                }
                            }
                        }
                    };

                    match outcome {
                        Ok(manager) => {
                            cached_account_info =
                                Some(crate::cmd::AccountInfoData::from_manager(&manager));
                            manager_ops = Some(spawn_manager_task(
                                executor,
                                manager,
                                store.clone(),
                                network_up,
                                event_tx.clone(),
                            ));
                        }
                        Err(()) => {
                            use presage::store::Store;
                            if let Err(e) = store.clone().clear().await {
                                log::warn!("worker/link: cleanup after a failed link: {}", e);
                            }
                        }
                    }
                }
                Ok(Cmd::GetAccountInfo) => {
                    log::info!("worker: Cmd::GetAccountInfo received");
                    let outcome = if let Some(info) = cached_account_info.as_ref() {
                        log::info!("worker: GetAccountInfo — serving from cache");
                        Ok(Some(info.clone()))
                    } else {
                        log::info!("worker: GetAccountInfo — cache miss, retrying load_registered");
                        match Manager::load_registered(store.clone()).await {
                            Ok(manager) => {
                                let info = crate::cmd::AccountInfoData::from_manager(&manager);
                                cached_account_info = Some(info.clone());
                                if manager_ops.is_none() {
                                    manager_ops = Some(spawn_manager_task(
                                        executor,
                                        manager,
                                        store.clone(),
                                        network_up,
                                        event_tx.clone(),
                                    ));
                                }
                                Ok(Some(info))
                            }
                            Err(presage::Error::NotYetRegisteredError) => Ok(None),
                            Err(e) => {
                                let msg = format!("{}", e);
                                log::warn!("worker: GetAccountInfo — load_registered err: {}", msg);
                                Err(msg)
                            }
                        }
                    };
                    if event_tx.send(Event::AccountInfo(outcome)).await.is_err() {
                        tracing::warn!("event channel dropped while sending AccountInfo");
                        break;
                    }
                }
                Ok(Cmd::StartReceive) => {
                    log::info!("worker: Cmd::StartReceive received");
                    let Some(ops) = manager_ops.as_ref() else {
                        log::warn!("worker: StartReceive — not linked");
                        let _ = event_tx
                            .send(Event::ReceiveError(NOT_LINKED.to_string()))
                            .await;
                        continue;
                    };
                    if ops.send(WorkerOp::StartReceive).await.is_err() {
                        manager_ops = None;
                        let _ = event_tx
                            .send(Event::ReceiveError(STOPPED.to_string()))
                            .await;
                    }
                }
                Ok(Cmd::SendMessage { recipient, body, timestamp }) => {
                    let Some(ops) = manager_ops.as_ref() else {
                        let _ = event_tx
                            .send(Event::SendError {
                                reason: NOT_LINKED.to_string(),
                                timestamp: Some(timestamp),
                            })
                            .await;
                        continue;
                    };
                    if ops
                        .send(WorkerOp::Send(InnerSend { recipient, body, timestamp }))
                        .await
                        .is_err()
                    {
                        manager_ops = None;
                        let _ = event_tx
                            .send(Event::SendError {
                                reason: STOPPED.to_string(),
                                timestamp: Some(timestamp),
                            })
                            .await;
                    }
                }
                Ok(Cmd::Logout) => {
                    log::info!("worker: Cmd::Logout received");
                    logged_out = true;
                    break;
                }
                Ok(Cmd::ResolveUsername(input)) => {
                    log::info!("worker: Cmd::ResolveUsername({:?})", presage_store_pddb::log_id(&input));
                    let Some(ops) = manager_ops.as_ref() else {
                        let _ = event_tx
                            .send(Event::UsernameResolveResult {
                                username: input,
                                result: Err(NOT_LINKED.to_string()),
                            })
                            .await;
                        continue;
                    };
                    if ops.send(WorkerOp::ResolveUsername(input.clone())).await.is_err() {
                        manager_ops = None;
                        let _ = event_tx
                            .send(Event::UsernameResolveResult {
                                username: input,
                                result: Err(STOPPED.to_string()),
                            })
                            .await;
                    }
                }
                Err(_) => {
                    tracing::debug!("signal-worker: cmd channel closed, exiting");
                    break;
                }
            }
        }

        drop(manager_ops);
        logged_out
    }));

    // The app wipes the store on this event. No task of the executor runs from here on.
    if logged_out {
        log::info!("worker: stopped for the wipe; emitting LoggedOut");
        let _ = logged_out_tx.send_blocking(Event::LoggedOut);
    }
}

async fn handle_link_device(
    store: PddbStore,
    event_tx: Sender<Event>,
    device_name: String,
) -> Result<Manager<PddbStore, Registered>, ()> {
    use futures::channel::oneshot;
    use futures::future;

    log::info!("worker/link: begin (device_name={})", presage_store_pddb::log_private(&device_name));

    let (url_tx, url_rx) = oneshot::channel::<url::Url>();
    let event_tx_for_url = event_tx.clone();

    let forwarder = async move {
        match url_rx.await {
            Ok(url) => {
                #[cfg(feature = "link-uri-uart")]
                log::info!("worker/link: URL received from libsignal: {}", url);
                #[cfg(not(feature = "link-uri-uart"))]
                log::info!("worker/link: link URL received ({} bytes)", url.as_str().len());
                if let Err(e) = event_tx_for_url.send(Event::LinkUrl(url.to_string())).await {
                    log::warn!("worker/link: event_tx send LinkUrl failed: {:?}", e);
                }
            }
            Err(e) => {
                log::warn!("worker/link: url_rx closed before URL: {:?}", e);
            }
        }
    };

    log::info!("worker/link: calling Manager::link_secondary_device");
    let (link_result, _) = future::join(
        Manager::link_secondary_device(store, SignalServers::Production, device_name, url_tx),
        forwarder,
    )
    .await;
    log::info!("worker/link: link_secondary_device returned");

    match link_result {
        Ok(manager) => {
            let data = manager.registration_data();
            let device_name = data.device_name.clone().unwrap_or_default();
            let aci = data.service_ids.aci.to_string();
            let phone = data.phone_number.to_string();
            let _ = event_tx.send(Event::LinkComplete { device_name, aci, phone }).await;
            log::info!("worker/link: skipping request_contacts (deferred to user-triggered Sync)");
            Ok(manager)
        }
        Err(e) => {
            let _ = event_tx.send(Event::LinkError(format!("{e}"))).await;
            Err(())
        }
    }
}

struct InnerSend {
    recipient: String,
    body: String,
    timestamp: u64,
}

enum WorkerOp {
    StartReceive,
    Send(InnerSend),
    ResolveUsername(String),
}

fn spawn_manager_task(
    executor: &'static LocalExecutor<'static>,
    manager: Manager<PddbStore, Registered>,
    store: PddbStore,
    network_up: fn() -> bool,
    event_tx: Sender<Event>,
) -> Sender<WorkerOp> {
    let (op_tx, op_rx) = async_channel::bounded::<WorkerOp>(8);
    keep_panics_off_the_screen();
    executor.spawn(restart_after_panic(manager, store, network_up, event_tx, op_rx)).detach();
    op_tx
}

// On Xous the default hook draws a box over the screen that stays until a reboot, even if the
// panic is caught, and prints the message, which can hold data chosen by a sender.
fn keep_panics_off_the_screen() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| match info.location() {
            Some(at) if thread::current().name() == Some(WORKER_THREAD) => {
                log::error!("worker: panicked at {}:{}", at.file(), at.line());
            }
            _ => default(info),
        }));
    });
}

type PendingSends =
    std::collections::HashMap<u64, (presage::libsignal_service::protocol::ServiceId, std::time::Instant)>;

#[derive(Default)]
struct Answers {
    in_hand: RefCell<Option<AckHandle>>,
    waiting: RefCell<Vec<AckHandle>>,
    one_stays: Cell<bool>,
}

impl Answers {
    fn arrived(&self, ack: AckHandle, store: &PddbStore) {
        if let Err(e) = store.message_arrives() {
            log::warn!("worker: an envelope that fails cannot be taken back: {e}");
        }
        self.in_hand.replace(Some(ack));
    }

    fn handled(&self, result: Result<(), ServiceError>, store: &PddbStore) {
        let ack = self.in_hand.take();
        let Err(e) = result else {
            self.waiting.borrow_mut().extend(ack);
            return;
        };
        if storage_failed(&e) {
            log::warn!("worker: the storage failed on an envelope, it stays on the server");
            self.one_stays.set(true);
        } else if self.one_stays.get() {
            log::warn!("worker: an envelope may need one that stays on the server, it stays too");
        } else {
            self.waiting.borrow_mut().extend(ack);
            return;
        }
        if let Err(e) = store.take_back_message() {
            log::warn!("worker: its session is not taken back: {e}");
        }
    }
}

fn storage_failed(error: &ServiceError) -> bool {
    match error {
        ServiceError::SignalProtocolError(e) => is_backend_error(e),
        ServiceError::SealedSenderDecryptionError(e) => is_backend_error(&e.inner),
        _ => false,
    }
}

#[derive(Default)]
struct KeptState {
    receiving: bool,
    fetched_or_failed: std::collections::HashSet<presage::libsignal_service::prelude::Uuid>,
    pending_unconfirmed_sends: PendingSends,
    next_save: Option<std::time::Instant>,
    fetched_again: u32,
    answers: Rc<Answers>,
}

impl KeptState {
    fn save(&mut self, store: &PddbStore, when: &str) -> bool {
        let now = std::time::Instant::now();
        if self.next_save.is_some_and(|next| now < next) {
            return false;
        }
        match store.flush_sessions() {
            Ok(0) => {}
            Ok(n) => log::info!("worker: {when}, wrote {n} session(s)"),
            Err(e) => {
                log::warn!("worker: {when}, flush_sessions failed: {e}");
                self.next_save = Some(now + SESSION_WRITE_RETRY);
                return false;
            }
        }
        true
    }

    fn save_and_answer(&mut self, store: &PddbStore, when: &str) {
        if self.answers.in_hand.borrow().is_some() {
            return;
        }
        let saved = self.save(store, when);
        let waiting = self.answers.waiting.take();
        if waiting.is_empty() {
            return;
        }
        if saved {
            log::info!("worker: {when}, answering {} envelope(s)", waiting.len());
            waiting.into_iter().for_each(AckHandle::ack);
        } else {
            log::warn!("worker: {when}, not saved, {} envelope(s) stay on the server", waiting.len());
        }
    }
}

fn fetch_again_delay(first: Duration, times: u32) -> Duration {
    (first * (1 << times.min(6))).min(MAX_FETCH_AGAIN)
}

fn restart_delay(panics: u32) -> Duration { Duration::from_secs(1 << panics.min(16)).min(MAX_RESTART_DELAY) }

async fn restart_after_panic(
    manager: Manager<PddbStore, Registered>,
    store: PddbStore,
    network_up: fn() -> bool,
    event_tx: Sender<Event>,
    op_rx: Receiver<WorkerOp>,
) {
    use futures::FutureExt;

    let mut kept = KeptState::default();
    let mut panics = 0;
    loop {
        let started = std::time::Instant::now();
        let task = manager_task(
            manager.clone(),
            store.clone(),
            network_up,
            event_tx.clone(),
            op_rx.clone(),
            &mut kept,
        );
        if std::panic::AssertUnwindSafe(task).catch_unwind().await.is_ok() {
            return;
        }
        panics = if started.elapsed() > MAX_RESTART_DELAY { 1 } else { panics + 1 };
        let delay = restart_delay(panics);
        log::error!("worker: manager_task panicked (panic #{}), restart in {:?}", panics, delay);
        let in_hand = kept.answers.in_hand.take();
        kept.save_and_answer(&store, "stopped by a panic");
        if let Some(ack) = in_hand {
            ack.ack();
        }
        let text = format!("Signal stopped, starting it again in {} s", delay.as_secs());
        let _ = event_tx.send(Event::ReceiveError(text)).await;

        let mut pause = futures_timer::Delay::new(delay).fuse();
        loop {
            let op = futures::select! {
                op = op_rx.recv().fuse() => op,
                _ = pause => break,
            };
            let reason = "Signal is starting again, try once more".to_string();
            let answer = match op {
                Ok(WorkerOp::StartReceive) => {
                    kept.receiving = true;
                    continue;
                }
                Ok(WorkerOp::Send(send)) => Event::SendError { reason, timestamp: Some(send.timestamp) },
                Ok(WorkerOp::ResolveUsername(username)) => {
                    Event::UsernameResolveResult { username, result: Err(reason) }
                }
                Err(_) => return,
            };
            let _ = event_tx.send(answer).await;
        }
    }
}

fn slow_retry_delay(failures: u32, refusals: &RefusalWatch) -> Option<Duration> {
    if refusals.reported() {
        Some(REFUSED_RETRY_DELAY)
    } else if failures >= FAILURES_UNTIL_OFFLINE && refusals.count() == 0 {
        Some(OFFLINE_RETRY_DELAY)
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Told {
    Nothing,
    Connected,
    Trouble,
}

fn tells_failure(told: Told, offline: bool, failures: u32) -> bool {
    match told {
        Told::Nothing if offline => failures >= FAILURES_UNTIL_NO_NETWORK,
        Told::Nothing | Told::Connected => true,
        Told::Trouble => false,
    }
}

async fn network_came_up_within(delay: Duration, offline: bool, network_up: fn() -> bool) -> bool {
    let end = std::time::Instant::now() + delay;
    loop {
        if offline && network_up() {
            return true;
        }
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        futures_timer::Delay::new(if offline { left.min(NETWORK_POLL) } else { left }).await;
    }
}

async fn manager_task(
    mut manager: Manager<PddbStore, Registered>,
    store: PddbStore,
    network_up: fn() -> bool,
    event_tx: Sender<Event>,
    op_rx: Receiver<WorkerOp>,
    kept: &mut KeptState,
) {
    use futures::FutureExt;
    use futures::StreamExt;
    use futures::select;

    enum PumpExit {
        Reopen { reason: String },
        Shutdown,
        DrainProfiles,
        FetchAgain,
    }

    let mut told = Told::Nothing;

    let mut consecutive_failures: u32 = 0;

    let mut refusals = RefusalWatch::default();

    let mut offline_reported = false;

    let mut offline = false;

    let mut kept_stream = None;

    let mut opened_at = std::time::Instant::now();

    let mut queue_read = false;

    let mut pending_profile_fetches: Vec<(presage::libsignal_service::prelude::Uuid, [u8; 32])> = Vec::new();

    const PENDING_RECEIPT_GRACE: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 30 });

    const REAUTH_SETTLING_DELAY_MS: u64 = 10_000;

    const RECONNECT_THROTTLE_MS: u64 = 1_000;

    log::info!("worker: manager_task entered");

    'outer: loop {
        if !kept.receiving {
            sweep_expired_pending_sends(&mut kept.pending_unconfirmed_sends, Duration::ZERO, &event_tx).await;
            let op = if kept.pending_unconfirmed_sends.is_empty() {
                op_rx.recv().await
            } else {
                select! {
                    op = op_rx.recv().fuse() => op,
                    _ = futures_timer::Delay::new(std::time::Duration::from_secs(1)).fuse() => {
                        continue 'outer;
                    }
                }
            };
            match op {
                Ok(WorkerOp::StartReceive) => {
                    log::info!("worker: manager_task — StartReceive, opening stream");
                    kept.receiving = true;
                }
                Ok(op) => {
                    run_manager_op(&mut manager, op, &event_tx, kept, PENDING_RECEIPT_GRACE).await;
                }
                Err(_) => break 'outer,
            }
            continue 'outer;
        }

        if let Some(delay) = slow_retry_delay(consecutive_failures, &refusals) {
            if !refusals.reported() && !offline_reported {
                log::warn!(
                    "worker: manager_task: no connection after {} attempts, now trying every {:?}",
                    consecutive_failures,
                    delay,
                );
                offline_reported = true;
                let _ = event_tx
                    .send(Event::ReceiveError("no connection to Signal, still trying".to_string()))
                    .await;
            }
            sweep_expired_pending_sends(&mut kept.pending_unconfirmed_sends, Duration::ZERO, &event_tx).await;
            let op = select! {
                op = op_rx.recv().fuse() => Some(op),
                _ = network_came_up_within(delay, offline, network_up).fuse() => None,
            };
            match op {
                Some(Ok(op)) => {
                    run_manager_op(&mut manager, op, &event_tx, kept, PENDING_RECEIPT_GRACE).await;
                }
                Some(Err(_)) => break 'outer,
                None => {}
            }
        } else if consecutive_failures > 0 {
            let base_backoff_ms =
                (1000.0 * 1.5_f64.powi(consecutive_failures as i32 - 1)).min(MAX_RETRY_PAUSE_MS) as u64;

            let prev_close = manager.last_identified_close_code().await;
            let extra_delay_ms: u64 = match prev_close {
                Some(4401) => REAUTH_SETTLING_DELAY_MS,
                Some(4409) => RECONNECT_THROTTLE_MS,
                Some(1001) => RECONNECT_THROTTLE_MS,
                _ => 0,
            };
            let backoff_ms = base_backoff_ms + extra_delay_ms;

            log::info!(
                "worker: manager_task — backoff {}ms before re-open (consecutive_failures={}, prev_close={:?}, extra_delay_ms={})",
                backoff_ms,
                consecutive_failures,
                prev_close,
                extra_delay_ms,
            );
            if network_came_up_within(Duration::from_millis(backoff_ms), offline, network_up).await {
                log::info!("worker: manager_task: the network is up, trying again now");
                consecutive_failures = 0;
            }
        }

        offline = !network_up();
        let opened = match kept_stream.take() {
            Some(s) => Ok(s),
            None => {
                log::info!("worker: manager_task — opening receive_messages stream");
                let (arrived, handled) = (kept.answers.clone(), kept.answers.clone());
                let (before, after) = (store.clone(), store.clone());
                kept.answers.one_stays.set(false);
                let opened = manager
                    .receive_messages_with(
                        move |ack| arrived.arrived(ack, &before),
                        move |result| handled.handled(result, &after),
                    )
                    .await
                    .map(Box::pin);
                if opened.is_ok() {
                    log::info!("worker: manager_task — receive_messages OK");
                    opened_at = std::time::Instant::now();
                    queue_read = false;
                }
                opened
            }
        };
        let mut stream = match opened {
            Ok(s) => {
                if refusals.reported() || consecutive_failures >= FAILURES_UNTIL_OFFLINE {
                    consecutive_failures = 0;
                }
                offline_reported = false;
                refusals.accepted();
                s
            }
            Err(e) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                let err_str = e.to_string();
                log::warn!(
                    "worker: manager_task — receive_messages err (failure #{}): {}",
                    consecutive_failures,
                    err_str,
                );

                if refusals.should_report(&err_str, std::time::Instant::now()) {
                    log::error!(
                        "worker: manager_task: device refused {} times in a row; \
                         emitting Event::SignalAuthExpired",
                        refusals.count(),
                    );
                    told = Told::Trouble;
                    let _ = event_tx.send(Event::SignalAuthExpired(err_str)).await;
                    continue 'outer;
                }

                if tells_failure(told, offline, consecutive_failures) {
                    told = Told::Trouble;
                    let _ = event_tx.send(Event::ReceiveError(NOT_CONNECTED.to_string())).await;
                }
                continue 'outer;
            }
        };

        if told != Told::Connected {
            log::info!("worker: manager_task — sending ReceiveStarted");
            if event_tx.send(Event::ReceiveStarted).await.is_err() {
                return;
            }
            told = Told::Connected;
        }

        let exit: PumpExit = loop {
            select! {
                item = stream.next().fuse() => {
                    match item {
                        Some(item) => {
                            log::info!("worker: stream item received");
                            consecutive_failures = 0;
                            let queue_empty = matches!(item, presage::model::messages::Received::QueueEmpty);
                            if !process_received(
                                item,
                                &store,
                                &event_tx,
                                &mut pending_profile_fetches,
                                &mut kept.pending_unconfirmed_sends,
                            ).await {
                                return;
                            }
                            kept.answers.handled(Ok(()), &store);
                            if queue_empty {
                                queue_read = true;
                                kept.save_and_answer(&store, "queue empty");
                                if !kept.answers.one_stays.get() {
                                    kept.fetched_again = 0;
                                }
                            } else if kept.answers.waiting.borrow().len() >= UNANSWERED_MAX {
                                kept.save_and_answer(&store, "no pause yet");
                            }
                        }
                        None => {
                            break PumpExit::Reopen {
                                reason: "stream ended".to_string(),
                            };
                        }
                    }
                }
                op = op_rx.recv().fuse() => {
                    match op {
                        Ok(WorkerOp::StartReceive) => {
                            log::info!("worker: StartReceive — already running, idempotent drop");
                        }
                        Ok(op) => {
                            log::info!("worker: manager_task: running op, receive stream kept");
                            run_manager_op(
                                &mut manager,
                                op,
                                &event_tx,
                                kept,
                                PENDING_RECEIPT_GRACE,
                            )
                            .await;
                        }
                        Err(_) => {
                            break PumpExit::Shutdown;
                        }
                    }
                }
                _ = futures_timer::Delay::new(std::time::Duration::from_secs(1)).fuse() => {
                    if kept.answers.in_hand.borrow().is_none() {
                        let queue_done = queue_read || opened_at.elapsed() >= QUEUE_LIMIT;
                        let late_by = if queue_done { Duration::ZERO } else { REPORT_LIMIT };
                        sweep_expired_pending_sends(&mut kept.pending_unconfirmed_sends, late_by, &event_tx)
                            .await;
                    }
                    kept.save_and_answer(&store, "stream idle 1s");
                    if kept.answers.one_stays.get()
                        && kept.answers.in_hand.borrow().is_none()
                        && opened_at.elapsed() >= fetch_again_delay(FETCH_AGAIN, kept.fetched_again)
                    {
                        kept.fetched_again += 1;
                        break PumpExit::FetchAgain;
                    }
                    if !pending_profile_fetches.is_empty() {
                        log::info!(
                            "worker/profile: drain triggered by arrival ({} pending fetch(es), \
                             stream idle 1s); receive stream kept",
                            pending_profile_fetches.len(),
                        );
                        break PumpExit::DrainProfiles;
                    }
                }
            }
        };

        if matches!(exit, PumpExit::DrainProfiles) {
            kept_stream = Some(stream);
        } else {
            log::info!("worker: manager_task — dropping receive stream");
            drop(stream);
            kept.save_and_answer(&store, "receive stream ended");
            if !kept.answers.one_stays.get() {
                kept.fetched_again = 0;
            }
        }

        if !pending_profile_fetches.is_empty() {
            use presage::libsignal_service::protocol::{Aci, ServiceId};
            use presage::libsignal_service::zkgroup::profiles::ProfileKey;
            use presage::store::ContentsStore;
            let drained = std::mem::take(&mut pending_profile_fetches);
            for (aci_uuid, key_bytes) in drained {
                if !kept.fetched_or_failed.insert(aci_uuid) {
                    continue;
                }
                let key = ProfileKey::create(key_bytes);
                let aci = Aci::from(aci_uuid);
                let cache_state = match store.forget_profile(aci_uuid, key) {
                    Ok(()) => "purged",
                    Err(e) => {
                        log::warn!(
                            "worker/profile: cache purge failed for {}: {}",
                            presage_store_pddb::log_id(&aci_uuid.to_string()),
                            e
                        );
                        "purge-failed"
                    }
                };
                let key_matches_stored = match ContentsStore::profile_key(&store, &ServiceId::Aci(aci)).await
                {
                    Ok(Some(stored)) => stored.get_bytes() == key_bytes,
                    _ => false,
                };
                log::info!(
                    "worker/profile: fetch start aci={} cache={} key_src=message key_matches_stored={}",
                    presage_store_pddb::log_id(&aci_uuid.to_string()),
                    cache_state,
                    key_matches_stored,
                );
                match manager.retrieve_profile_by_uuid(aci, key).await {
                    Ok(profile) => {
                        let (given_len, family_len) = profile
                            .name
                            .as_ref()
                            .map(|n| {
                                (
                                    n.given_name.trim().chars().count(),
                                    n.family_name.as_deref().unwrap_or("").trim().chars().count(),
                                )
                            })
                            .unwrap_or((0, 0));
                        let name_str = profile
                            .name
                            .as_ref()
                            .map(|n| {
                                let g = n.given_name.trim();
                                let f = n.family_name.as_deref().unwrap_or("").trim();
                                if f.is_empty() { g.to_string() } else { format!("{} {}", g, f) }
                            })
                            .unwrap_or_default();
                        log::info!(
                            "worker/profile: fetch done aci={} source=network name_len={} given_len={} \
                             family_len={} name={}",
                            presage_store_pddb::log_id(&aci_uuid.to_string()),
                            name_str.chars().count(),
                            given_len,
                            family_len,
                            presage_store_pddb::log_private(&name_str),
                        );
                        if name_str.is_empty() {
                            kept.fetched_or_failed.remove(&aci_uuid);
                            continue;
                        }
                        let ok =
                            event_tx.send(Event::ContactResolved { aci_uuid, name: name_str }).await.is_ok();
                        log::info!(
                            "worker/profile: ContactResolved sent aci={} ok={}",
                            presage_store_pddb::log_id(&aci_uuid.to_string()),
                            ok
                        );
                    }
                    Err(e) => {
                        log::info!(
                            "worker/profile: {} fetch failed (will not retry this run): {}",
                            presage_store_pddb::log_id(&aci_uuid.to_string()),
                            e
                        );
                    }
                }
            }
        }

        match exit {
            PumpExit::Reopen { reason } => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                log::warn!(
                    "worker: manager_task — stream closed (failure #{}, reason={}), re-opening with backoff",
                    consecutive_failures,
                    reason,
                );
                told = Told::Trouble;
                let text = match manager.last_identified_close_code().await {
                    Some(4409) => "this device's link was used elsewhere, still trying".to_string(),
                    _ => CONNECTION_ENDED.to_string(),
                };
                let _ = event_tx.send(Event::ReceiveError(text)).await;
            }
            PumpExit::DrainProfiles => {
                log::info!("worker: manager_task: arrival drain done");
            }
            PumpExit::FetchAgain => {
                log::info!("worker: manager_task: a new connection for what stays on the server");
            }
            PumpExit::Shutdown => break 'outer,
        }
    }
    log::info!("worker: manager_task exiting (outer break)");
}

async fn process_received(
    item: presage::model::messages::Received,
    store: &PddbStore,
    event_tx: &Sender<Event>,
    pending_profile_fetches: &mut Vec<(presage::libsignal_service::prelude::Uuid, [u8; 32])>,
    pending_unconfirmed_sends: &mut PendingSends,
) -> bool {
    use presage::libsignal_service::content::ContentBody;
    use presage::model::messages::Received;

    let opened_at = clock_ms();
    log::info!(
        "worker: process_received variant={}",
        match &item {
            Received::Content(_) => "Content",
            Received::QueueEmpty => "QueueEmpty",
            Received::Contacts => "Contacts",
        }
    );
    match item {
        Received::Content(content) => {
            if let ContentBody::ReceiptMessage(rm) = &content.body {
                use presage::libsignal_service::proto::receipt_message::Type as RType;
                let sender = content.metadata.sender.service_id_string();
                let Some(rtype) = rm.r#type.and_then(|t| RType::try_from(t).ok()) else {
                    log::warn!(
                        "worker/receipt: unknown type={:?} from={} device={} ignored",
                        rm.r#type,
                        presage_store_pddb::log_id(&sender),
                        content.metadata.sender_device,
                    );
                    return true;
                };
                let mut timestamps = Vec::new();
                if rtype == RType::Delivery {
                    let start = rm.timestamp.len().saturating_sub(RECEIPT_TIMESTAMPS_MAX);
                    timestamps.extend_from_slice(&rm.timestamp[start..]);
                    timestamps.sort_unstable();
                    timestamps.dedup();
                }
                log::info!(
                    "worker/receipt: type={:?} from={} device={} listed={} taken={}",
                    rtype,
                    presage_store_pddb::log_id(&sender),
                    content.metadata.sender_device,
                    rm.timestamp.len(),
                    timestamps.len(),
                );
                if rtype == RType::Delivery {
                    for ts in &timestamps {
                        let waiting = pending_unconfirmed_sends.get(ts);
                        if waiting.is_some_and(|(recipient, _)| *recipient == content.metadata.sender) {
                            pending_unconfirmed_sends.remove(ts);
                            log::info!(
                                "worker/send: ts={} confirmed by DELIVERY receipt; emitting SendComplete \
                                 cause=delivery-receipt",
                                ts,
                            );
                            if event_tx.send(Event::SendComplete { timestamp: *ts }).await.is_err() {
                                return false;
                            }
                        }
                    }
                    if !timestamps.is_empty()
                        && event_tx.send(Event::DeliveryReceipt { timestamps, sender }).await.is_err()
                    {
                        return false;
                    }
                }
                return true;
            }
            log::info!(
                "worker: process_received Content body_kind={}",
                match &content.body {
                    presage::libsignal_service::content::ContentBody::NullMessage(_) => "NullMessage",
                    presage::libsignal_service::content::ContentBody::DataMessage(_) => "DataMessage",
                    presage::libsignal_service::content::ContentBody::SynchronizeMessage(_) =>
                        "SynchronizeMessage",
                    presage::libsignal_service::content::ContentBody::CallMessage(_) => "CallMessage",
                    presage::libsignal_service::content::ContentBody::ReceiptMessage(_) => "ReceiptMessage",
                    presage::libsignal_service::content::ContentBody::TypingMessage(_) => "TypingMessage",
                    presage::libsignal_service::content::ContentBody::DecryptionErrorMessage(_) =>
                        "DecryptionErrorMessage",
                    presage::libsignal_service::content::ContentBody::StoryMessage(_) => "StoryMessage",
                    presage::libsignal_service::content::ContentBody::PniSignatureMessage(_) =>
                        "PniSignatureMessage",
                    presage::libsignal_service::content::ContentBody::EditMessage(_) => "EditMessage",
                }
            );
            let group_of = |dm: &presage::libsignal_service::content::DataMessage| {
                dm.group_v2.as_ref().map(|g| g.master_key.clone().unwrap_or_default())
            };
            let (body, group_master_key, outgoing, peer) = match &content.body {
                ContentBody::DataMessage(dm) => (
                    describe::shown_text(dm),
                    group_of(dm),
                    false,
                    content.metadata.sender.service_id_string(),
                ),
                ContentBody::SynchronizeMessage(sm) => {
                    let sent = sm.sent.as_ref();
                    match sent.and_then(|s| s.message.as_ref()) {
                        Some(dm) => {
                            let group = group_of(dm);
                            let dest = sent
                                .and_then(|s| s.parse_destination_service_id())
                                .map(|id| id.service_id_string());
                            match (group.is_some(), dest) {
                                (true, _) => (
                                    describe::shown_text(dm),
                                    group,
                                    true,
                                    content.metadata.sender.service_id_string(),
                                ),
                                (false, Some(dest)) => (describe::shown_text(dm), None, true, dest),
                                (false, None) => {
                                    log::warn!("worker: a sent transcript without a recipient is dropped");
                                    return true;
                                }
                            }
                        }
                        None => (String::new(), None, true, String::new()),
                    }
                }
                _ => return true,
            };
            if body.is_empty() {
                return true;
            }
            let sender_sid = content.metadata.sender;
            let sender = peer;
            let timestamp = content.metadata.timestamp;
            mark_at("recv-opened", timestamp, opened_at);

            use presage::libsignal_service::protocol::ServiceId;
            use presage::store::ContentsStore;
            let lookup_sid =
                if outgoing { ServiceId::parse_from_service_id_string(&sender) } else { Some(sender_sid) };
            let (sender_phone, sender_name) = match lookup_sid {
                Some(sid) => match store.contact_by_id(&sid).await {
                    Ok(Some(c)) => {
                        let phone = c.phone_number.as_ref().map(cmd::plain_number);
                        let name = if c.name.is_empty() { None } else { Some(c.name) };
                        (phone, name)
                    }
                    _ => (None, None),
                },
                None => (None, None),
            };

            if sender_name.is_none()
                && let ContentBody::DataMessage(dm) = &content.body
                && let Some(key_bytes) = dm.profile_key.as_ref()
                && key_bytes.len() == 32
                && let presage::libsignal_service::protocol::ServiceId::Aci(aci) = sender_sid
            {
                let aci_uuid: presage::libsignal_service::prelude::Uuid = aci.into();
                let mut bytes = [0u8; 32];
                bytes.copy_from_slice(key_bytes);
                pending_profile_fetches.push((aci_uuid, bytes));
            }

            let group_title = match group_master_key.as_deref() {
                Some(key_bytes) if key_bytes.len() == 32 => {
                    let mut key = [0u8; 32];
                    key.copy_from_slice(key_bytes);
                    match store.group(key).await {
                        Ok(Some(g)) if !g.title.is_empty() => Some(g.title),
                        _ => None,
                    }
                }
                _ => None,
            };

            mark("recv-passed", timestamp);
            event_tx
                .send(Event::Message {
                    sender,
                    sender_phone,
                    sender_name,
                    body,
                    timestamp,
                    group_master_key,
                    group_title,
                    outgoing,
                })
                .await
                .is_ok()
        }
        Received::QueueEmpty => true,
        Received::Contacts => {
            tracing::debug!("contact-sync batch absorbed by store");
            true
        }
    }
}

async fn sweep_expired_pending_sends(
    pending: &mut PendingSends,
    late_by: Duration,
    event_tx: &Sender<Event>,
) {
    if pending.is_empty() {
        return;
    }
    let now = std::time::Instant::now();
    let expired: Vec<u64> = pending
        .iter()
        .filter_map(|(ts, (_, deadline))| if now >= *deadline + late_by { Some(*ts) } else { None })
        .collect();
    for ts in expired {
        pending.remove(&ts);
        log::info!(
            "worker/send: pending ts={} grace expired with no delivery receipt; emitting SendUnconfirmed",
            ts,
        );
        let _ = event_tx.send(Event::SendUnconfirmed { timestamp: ts }).await;
    }
}

async fn run_manager_op(
    manager: &mut Manager<PddbStore, Registered>,
    op: WorkerOp,
    event_tx: &Sender<Event>,
    kept: &mut KeptState,
    pending_grace: std::time::Duration,
) {
    match op {
        WorkerOp::StartReceive => {}
        WorkerOp::Send(send) => handle_send(manager, send, event_tx, kept, pending_grace).await,
        WorkerOp::ResolveUsername(input) => handle_resolve_username(manager, input, event_tx).await,
    }
}

async fn handle_resolve_username(
    manager: &mut Manager<PddbStore, Registered>,
    input: String,
    event_tx: &Sender<Event>,
) {
    let result = match manager.lookup_username(&input).await {
        Ok(Some(aci)) => {
            let uuid: presage::libsignal_service::prelude::Uuid = aci.into();
            log::info!(
                "worker/username: {:?} → {}",
                presage_store_pddb::log_id(&input),
                presage_store_pddb::log_id(&uuid.to_string())
            );
            Ok(Some(uuid))
        }
        Ok(None) => {
            log::info!("worker/username: {:?} not found", presage_store_pddb::log_id(&input));
            Ok(None)
        }
        Err(e) => {
            log::warn!("worker/username: {:?} err: {}", presage_store_pddb::log_id(&input), e);
            Err(match e {
                presage::Error::InvalidUsername(_) => INVALID_USERNAME,
                _ => LOOKUP_FAILED,
            }
            .to_string())
        }
    };
    let _ = event_tx.send(Event::UsernameResolveResult { username: input, result }).await;
}

fn websocket_closed<S: std::error::Error>(e: &presage::Error<S>) -> bool {
    match e {
        presage::Error::ServiceError(ServiceError::WsClosing { .. }) => true,
        presage::Error::MessageSenderError(e) => {
            matches!(**e, MessageSenderError::ServiceError(ServiceError::WsClosing { .. }))
        }
        _ => false,
    }
}

fn may_have_arrived<S: std::error::Error>(e: &presage::Error<S>) -> bool {
    let presage::Error::MessageSenderError(e) = e else { return false };
    let MessageSenderError::ServiceError(e) = &**e else { return false };
    match e {
        ServiceError::Unauthorized
        | ServiceError::NotFoundError
        | ServiceError::RateLimitExceeded { .. }
        | ServiceError::ProofRequiredError(_)
        | ServiceError::MismatchedDevicesException(_)
        | ServiceError::StaleDevices(_)
        | ServiceError::SignalProtocolError(_) => false,
        ServiceError::UnhandledResponseCode { http_code } => *http_code >= 500,
        _ => true,
    }
}

async fn handle_send(
    manager: &mut Manager<PddbStore, Registered>,
    send: InnerSend,
    event_tx: &Sender<Event>,
    kept: &mut KeptState,
    pending_grace: std::time::Duration,
) {
    use futures::FutureExt;
    use presage::libsignal_service::content::ContentBody;
    use presage::libsignal_service::prelude::Uuid;
    use presage::libsignal_service::proto::DataMessage;
    use presage::libsignal_service::protocol::{Aci, ServiceId};

    let timestamp = send.timestamp;
    mark("send-taken", timestamp);
    let _perf_handle_send_start = std::time::Instant::now();
    log::info!(
        "perf/cold-send: START ts={} body_len={} recipient={}",
        timestamp,
        send.body.len(),
        presage_store_pddb::log_id(send.recipient.trim()),
    );
    log::info!("perf/send: handle_send entry ts={} body_len={}", timestamp, send.body.len());
    log::info!(
        "worker/send: handle_send entered; recipient_raw={:?} body_len={} ts={}",
        presage_store_pddb::log_id(&send.recipient),
        send.body.len(),
        timestamp,
    );

    let recipient = if let Ok(uuid) = Uuid::parse_str(send.recipient.trim()) {
        log::info!("worker/send: recipient parsed as UUID={}", presage_store_pddb::log_id(&uuid.to_string()));
        ServiceId::Aci(Aci::from_uuid_bytes(uuid.into_bytes()))
    } else {
        log::warn!("worker/send: recipient parse failed: {:?}", presage_store_pddb::log_id(&send.recipient));
        let _ = event_tx
            .send(Event::SendError { reason: NOT_AN_ACCOUNT.to_string(), timestamp: Some(timestamp) })
            .await;
        return;
    };

    let content_body = ContentBody::DataMessage(DataMessage {
        body: Some(send.body),
        timestamp: Some(timestamp),
        ..Default::default()
    });

    log::info!(
        "worker/send: calling manager.send_message ts={} (heavy path on first-send: prekey bundle fetch + PQXDH + double-ratchet init + PDDB write)",
        timestamp
    );

    const SEND_MAX_ATTEMPTS: u32 = 6;
    const SEND_PAUSE: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 1000 });

    fn backoff_for(next_attempt: u32) -> std::time::Duration { SEND_PAUSE * (1 << next_attempt.min(5)) }

    let store = manager.store().clone();
    kept.save_and_answer(&store, "before a send");
    let _sending = store.sending();
    let mut unconfirmed = false;

    for attempt in 1..=SEND_MAX_ATTEMPTS {
        log::info!("worker/send: attempt {}/{} ts={}", attempt, SEND_MAX_ATTEMPTS, timestamp,);

        let pipeline_start = std::time::Instant::now();
        let sending = manager.send_message(recipient, content_body.clone(), timestamp);
        let sending = std::panic::AssertUnwindSafe(sending).catch_unwind();
        let limit = async {
            futures_timer::Delay::new(SEND_LIMIT).await;
            None
        };
        let outcome = futures_lite::future::or(async { Some(sending.await) }, limit).await;
        let Some(outcome) = outcome else {
            log::warn!("worker/send: ts={} no answer within {:?}", timestamp, SEND_LIMIT);
            let deadline = std::time::Instant::now() + pending_grace;
            kept.pending_unconfirmed_sends.insert(timestamp, (recipient, deadline));
            return;
        };
        let pipeline_ms = pipeline_start.elapsed().as_millis() as u64;
        if matches!(outcome, Ok(Ok(()))) {
            mark("send-returned", timestamp);
        }
        log::info!(
            "perf/send: manager.send_message returned ts={} attempt={} pipeline_ms={} result={:?}",
            timestamp,
            attempt,
            pipeline_ms,
            match &outcome {
                Ok(Ok(())) => "ok",
                Ok(Err(_)) => "err",
                Err(_) => "panic",
            }
        );
        let result_kind = match &outcome {
            Ok(Ok(())) => "ok",
            Ok(Err(_)) => "err",
            Err(_) => "panic",
        };
        log::info!(
            "worker/send: attempt {} returned pipeline_ms={} result={}",
            attempt,
            pipeline_ms,
            result_kind,
        );

        match outcome {
            Ok(Ok(())) => {
                log::info!(
                    "worker/send: SendComplete ts={} cause=server-accept (attempt {})",
                    timestamp,
                    attempt
                );
                let _ = event_tx.send(Event::SendComplete { timestamp }).await;

                let _perf_pre_flush = std::time::Instant::now();
                kept.save_and_answer(&store, "after a send");
                let _perf_flush_ms = _perf_pre_flush.elapsed().as_millis();
                mark("send-saved", timestamp);
                log::info!(
                    "perf/send: sessions saved ts={} attempt={} flush_sessions_ms={}",
                    timestamp,
                    attempt,
                    _perf_flush_ms
                );
                log::info!(
                    "perf/cold-send: END ts={} attempt={} handle_send_total_ms={}",
                    timestamp,
                    attempt,
                    _perf_handle_send_start.elapsed().as_millis()
                );
                return;
            }
            Ok(Err(e)) => {
                log::warn!("worker/send: attempt {} Err: {}", attempt, e);
                let retryable = websocket_closed(&e);
                unconfirmed |= may_have_arrived(&e);
                if retryable && attempt < SEND_MAX_ATTEMPTS {
                    let delay = backoff_for(attempt);
                    log::info!(
                        "worker/send: WsClosing-shaped error; sleeping {:?} then retrying (attempt {}->{} of {})",
                        delay,
                        attempt,
                        attempt + 1,
                        SEND_MAX_ATTEMPTS,
                    );
                    futures_timer::Delay::new(delay).await;
                    continue;
                }
                if retryable && unconfirmed {
                    let deadline = std::time::Instant::now() + pending_grace;
                    kept.pending_unconfirmed_sends.insert(timestamp, (recipient, deadline));
                    log::info!(
                        "worker/send: ts={} retries exhausted with WsClosing-shaped error; \
                         deferring SendUnconfirmed for {:?} pending delivery receipt",
                        timestamp,
                        pending_grace,
                    );
                    return;
                }
                let _ = event_tx.send(failed_send(timestamp, unconfirmed)).await;
                return;
            }
            Err(panic_payload) => {
                let msg = if let Some(s) = panic_payload.downcast_ref::<&'static str>() {
                    (*s).to_string()
                } else if let Some(s) = panic_payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "unknown panic payload".to_string()
                };
                log::error!("worker/send: PANIC inside manager.send_message attempt {}: {}", attempt, msg,);
                let _ = event_tx.send(Event::SendUnconfirmed { timestamp }).await;
                return;
            }
        }
    }
}

fn failed_send(timestamp: u64, unconfirmed: bool) -> Event {
    if unconfirmed {
        Event::SendUnconfirmed { timestamp }
    } else {
        Event::SendError { reason: SEND_FAILED.to_string(), timestamp: Some(timestamp) }
    }
}

#[cfg(test)]
fn network_is_up() -> bool { true }

#[cfg(test)]
mod account_test;
#[cfg(test)]
mod send_test;

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../sigchat/dialogue.rs"]
mod dialogue;
#[cfg(test)]
#[allow(dead_code)]
#[path = "../../sigchat/msgreq.rs"]
mod msgreq;
#[cfg(test)]
#[allow(dead_code)]
const INBOX_CAPACITY: usize = 5;
#[cfg(test)]
#[allow(dead_code)]
const THREAD_CAPACITY: usize = INBOX_CAPACITY;

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    const CHAN_CAP: usize = 16;

    fn spawn() -> (Sender<Cmd>, Receiver<Event>, JoinHandle<()>) {
        let (cmd_tx, cmd_rx) = async_channel::bounded(CHAN_CAP);
        let (event_tx, event_rx) = async_channel::bounded(CHAN_CAP);
        let store = PddbStore::with_mock_backend();
        let handle = run_signal_worker(store, network_is_up, cmd_rx, event_tx);
        (cmd_tx, event_rx, handle)
    }

    #[test]
    fn sweep_expired_pending_sends_reports_expired_entries_only() {
        use std::time::{Duration, Instant};

        let (event_tx, event_rx) = async_channel::bounded::<Event>(8);
        let mut pending = PendingSends::new();
        let recipient = || test_metadata().destination;
        let now = Instant::now();
        pending.insert(100, (recipient(), now - Duration::from_secs(1)));
        pending.insert(200, (recipient(), now + Duration::from_secs(60)));
        pending.insert(300, (recipient(), now - Duration::from_millis(1)));
        pending.insert(400, (recipient(), now - Duration::from_secs(20)));

        let mut sweep = |late_by| {
            futures::executor::block_on(super::sweep_expired_pending_sends(&mut pending, late_by, &event_tx))
        };
        sweep(Duration::from_secs(20));
        assert!(matches!(event_rx.try_recv(), Ok(Event::SendUnconfirmed { timestamp: 400 })));
        assert!(event_rx.try_recv().is_err(), "the others are not that late");
        sweep(Duration::ZERO);

        let mut got_ts: Vec<u64> = Vec::new();
        while let Ok(e) = event_rx.try_recv() {
            match e {
                Event::SendUnconfirmed { timestamp } => got_ts.push(timestamp),
                other => panic!("unexpected event: {other:?}"),
            }
        }
        got_ts.sort();
        assert_eq!(got_ts, vec![100, 300]);
        assert!(pending.contains_key(&200));
        assert!(!pending.contains_key(&100));
        assert!(!pending.contains_key(&300));
    }

    #[test]
    fn manager_ops_before_link_error_cleanly() {
        let (cmd_tx, event_rx, handle) = spawn();

        cmd_tx
            .send_blocking(Cmd::SendMessage {
                recipient: "nobody".to_string(),
                body: "hi".to_string(),
                timestamp: 42,
            })
            .unwrap();
        match event_rx.recv_blocking().unwrap() {
            Event::SendError { reason, timestamp } => {
                assert_eq!(reason, "not linked yet");
                assert_eq!(timestamp, Some(42));
            }
            other => panic!("unexpected event: {other:?}"),
        }

        cmd_tx.send_blocking(Cmd::StartReceive).unwrap();
        match event_rx.recv_blocking().unwrap() {
            Event::ReceiveError(reason) => {
                assert_eq!(reason, "not linked yet")
            }
            other => panic!("unexpected event: {other:?}"),
        }

        cmd_tx.send_blocking(Cmd::ResolveUsername("alice.42".to_string())).unwrap();
        match event_rx.recv_blocking().unwrap() {
            Event::UsernameResolveResult { username, result: Err(reason) } => {
                assert_eq!(username, "alice.42");
                assert_eq!(reason, "not linked yet")
            }
            other => panic!("unexpected event: {other:?}"),
        }

        drop(cmd_tx);
        handle.join().unwrap();
    }

    #[test]
    fn link_device_refused_on_stale_store() {
        use std::sync::Arc;

        use presage_store_pddb::{KvBackend, MockBackend};

        let backend = Arc::new(MockBackend::new());
        backend.put("signal.protocol.aci.kyber_prekey", "17", &[0u8; 4]).unwrap();

        let (cmd_tx, cmd_rx) = async_channel::bounded(CHAN_CAP);
        let (event_tx, event_rx) = async_channel::bounded(CHAN_CAP);
        let handle = run_signal_worker(PddbStore::new(backend), network_is_up, cmd_rx, event_tx);

        cmd_tx.send_blocking(Cmd::LinkDevice { device_name: "test".to_string() }).unwrap();
        match event_rx.recv_blocking().unwrap() {
            Event::StaleStoreDetected => {}
            other => panic!("unexpected event: {other:?}"),
        }

        cmd_tx.send_blocking(Cmd::GetAccountInfo).unwrap();
        assert!(matches!(event_rx.recv_blocking().unwrap(), Event::AccountInfo(Ok(None))));

        drop(cmd_tx);
        handle.join().unwrap();
    }

    #[test]
    fn twenty_network_failures_slow_the_retries_until_one_succeeds() {
        let mut refusals = RefusalWatch::default();
        for failures in 1..=100 {
            assert!(!refusals.should_report("tls connect: failed to lookup", Instant::now()));
            let expected = (failures >= 20).then_some(OFFLINE_RETRY_DELAY);
            assert_eq!(slow_retry_delay(failures, &refusals), expected, "failure {failures}");
        }
        refusals.accepted();
        assert_eq!(slow_retry_delay(0, &refusals), None);
        assert_eq!(slow_retry_delay(1, &refusals), None);
    }

    #[test]
    fn a_refused_device_keeps_its_own_pace() {
        let refused = xous_net_bridge::SIGNED_IN_403;
        let start = Instant::now();
        let mut refusals = RefusalWatch::default();
        for i in 0..4 {
            assert!(!refusals.should_report(refused, start + Duration::from_secs(60 * i)));
            assert_eq!(slow_retry_delay(30, &refusals), None);
        }
        assert!(refusals.should_report(refused, start + Duration::from_secs(240)));
        assert_eq!(slow_retry_delay(30, &refusals), Some(REFUSED_RETRY_DELAY));
        assert!(!refusals.should_report("tls connect: failed to lookup", start + Duration::from_secs(300)));
        assert_eq!(slow_retry_delay(30, &refusals), Some(REFUSED_RETRY_DELAY));
    }

    #[test]
    fn dropping_cmd_channel_shuts_down_cleanly() {
        let (cmd_tx, event_rx, handle) = spawn();
        cmd_tx.send_blocking(Cmd::GetAccountInfo).unwrap();
        assert!(matches!(event_rx.recv_blocking().unwrap(), Event::AccountInfo(Ok(None))));
        drop(cmd_tx);
        let _ = event_rx.recv_blocking();
        handle.join().unwrap();
    }

    use presage::libsignal_service::content::{
        Content, ContentBody, DataMessage, GroupContextV2, Metadata, SyncMessage, sync_message,
    };
    use presage::libsignal_service::proto::ReceiptMessage;
    use presage::libsignal_service::protocol::{Aci, ServiceId};

    const MASTER_KEY: [u8; 32] = [7u8; 32];

    fn test_metadata() -> Metadata {
        use presage::libsignal_service::prelude::Uuid;
        let sender = ServiceId::Aci(Aci::from(Uuid::from_u128(0x1111_2222_3333_4444_5555_0001)));
        let destination = ServiceId::Aci(Aci::from(Uuid::from_u128(0xaaaa_bbbb_cccc_dddd_eeee_0002)));
        Metadata {
            sender,
            destination,
            sender_device: 1u32.try_into().unwrap(),
            timestamp: 1_700_000_000_000,
            needs_receipt: false,
            unidentified_sender: false,
            was_plaintext: false,
            server_guid: None,
        }
    }

    fn data_message(body: &str, group: bool) -> DataMessage {
        DataMessage {
            body: Some(body.to_string()),
            group_v2: group.then(|| GroupContextV2 {
                master_key: Some(MASTER_KEY.to_vec()),
                revision: Some(1),
                group_change: None,
            }),
            ..Default::default()
        }
    }

    fn process_one(body: ContentBody) -> Vec<Event> {
        let mut pending = std::collections::HashMap::new();
        process_one_with_pending(body, &mut pending)
    }

    fn process_one_with_pending(body: ContentBody, pending: &mut PendingSends) -> Vec<Event> {
        let store = PddbStore::with_mock_backend();
        let (event_tx, event_rx) = async_channel::bounded::<Event>(8);
        let content = Content::from_body(body, test_metadata());
        let mut fetches = Vec::new();
        let keep_going = futures::executor::block_on(super::process_received(
            presage::model::messages::Received::Content(Box::new(content)),
            &store,
            &event_tx,
            &mut fetches,
            pending,
        ));
        assert!(keep_going);
        let mut events = Vec::new();
        while let Ok(e) = event_rx.try_recv() {
            events.push(e);
        }
        events
    }

    #[test]
    fn inbound_group_data_message_is_group_tagged() {
        let events = process_one(ContentBody::DataMessage(data_message("the party is off", true)));
        match events.as_slice() {
            [Event::Message { body, group_master_key, .. }] => {
                assert_eq!(body, "the party is off");
                assert_eq!(group_master_key.as_deref(), Some(&MASTER_KEY[..]));
            }
            other => panic!("unexpected events: {other:?}"),
        }
    }

    #[test]
    fn inbound_one_to_one_data_message_is_not_group_tagged() {
        let events = process_one(ContentBody::DataMessage(data_message("hi", false)));
        match events.as_slice() {
            [Event::Message { group_master_key: None, .. }] => {}
            other => panic!("unexpected events: {other:?}"),
        }
    }

    #[test]
    fn sync_sent_group_transcript_is_group_tagged() {
        let sm = SyncMessage {
            sent: Some(sync_message::Sent {
                message: Some(data_message("sent to the room", true)),
                ..Default::default()
            }),
            ..Default::default()
        };
        let events = process_one(ContentBody::SynchronizeMessage(sm));
        match events.as_slice() {
            [Event::Message { group_master_key, .. }] => {
                assert_eq!(group_master_key.as_deref(), Some(&MASTER_KEY[..]));
            }
            other => panic!("unexpected events: {other:?}"),
        }
    }

    #[test]
    fn sync_sent_one_to_one_transcript_is_not_mistagged() {
        const DEST: &str = "99999999-8888-7777-6666-555544443333";
        let sm = SyncMessage {
            sent: Some(sync_message::Sent {
                message: Some(data_message("just for you", false)),
                destination_service_id: Some(DEST.to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let events = process_one(ContentBody::SynchronizeMessage(sm));
        match events.as_slice() {
            [Event::Message { group_master_key: None, body, sender, outgoing: true, .. }] => {
                assert_eq!(body, "just for you");
                assert_eq!(sender, DEST);
            }
            other => panic!("unexpected events: {other:?}"),
        }
    }

    #[test]
    fn a_picture_without_text_is_passed_on_as_a_line() {
        use presage::libsignal_service::proto::AttachmentPointer;

        const DEST: &str = "99999999-8888-7777-6666-555544443333";
        let picture = |group: bool| DataMessage {
            body: None,
            attachments: vec![AttachmentPointer {
                content_type: Some("image/jpeg".into()),
                size: Some(81_000),
                ..Default::default()
            }],
            ..data_message("", group)
        };
        let copy = |group: bool| {
            ContentBody::SynchronizeMessage(SyncMessage {
                sent: Some(sync_message::Sent {
                    message: Some(picture(group)),
                    destination_service_id: (!group).then(|| DEST.to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            })
        };
        for (what, content, from_phone) in [
            ("received", ContentBody::DataMessage(picture(false)), false),
            ("copy to a person", copy(false), true),
            ("copy to a group", copy(true), true),
        ] {
            match process_one(content).as_slice() {
                [Event::Message { body, outgoing, .. }] => {
                    assert_eq!(body, "[photo, 81 kB]", "{what}");
                    assert_eq!(*outgoing, from_phone, "{what}");
                }
                other => panic!("{what}: unexpected events: {other:?}"),
            }
        }
    }

    fn receipt_message(
        rtype: presage::libsignal_service::proto::receipt_message::Type,
        ts: &[u64],
    ) -> ContentBody {
        ContentBody::ReceiptMessage(presage::libsignal_service::proto::ReceiptMessage {
            r#type: Some(rtype as i32),
            timestamp: ts.to_vec(),
        })
    }

    #[test]
    fn delivery_receipt_emits_delivery_receipt_event_for_every_timestamp() {
        use presage::libsignal_service::proto::receipt_message::Type as RType;
        let mut pending = std::collections::HashMap::new();
        let events = process_one_with_pending(receipt_message(RType::Delivery, &[111, 222]), &mut pending);
        let expected_sender = test_metadata().sender.service_id_string();
        match events.as_slice() {
            [Event::DeliveryReceipt { timestamps, sender }] => {
                assert_eq!(timestamps, &vec![111, 222]);
                assert_eq!(sender, &expected_sender);
            }
            other => panic!("unexpected events: {other:?}"),
        }
    }

    #[test]
    fn delivery_receipt_still_confirms_grace_window_sends_with_send_complete() {
        use std::time::{Duration, Instant};

        use presage::libsignal_service::proto::receipt_message::Type as RType;
        let mut pending = std::collections::HashMap::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        pending.insert(333u64, (test_metadata().sender, deadline));
        let events = process_one_with_pending(receipt_message(RType::Delivery, &[333]), &mut pending);
        match events.as_slice() {
            [Event::SendComplete { timestamp: 333 }, Event::DeliveryReceipt { timestamps, .. }] => {
                assert_eq!(timestamps, &vec![333]);
            }
            other => panic!("unexpected events: {other:?}"),
        }
        assert!(pending.is_empty(), "grace-window entry must be consumed");
    }

    #[test]
    fn a_receipt_from_someone_else_confirms_no_waiting_send() {
        use presage::libsignal_service::proto::receipt_message::Type as RType;
        let mut pending = std::collections::HashMap::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        pending.insert(333u64, (test_metadata().destination, deadline));
        let events = process_one_with_pending(receipt_message(RType::Delivery, &[333]), &mut pending);
        assert!(
            matches!(events.as_slice(), [Event::DeliveryReceipt { .. }]),
            "unexpected events: {events:?}"
        );
        assert!(pending.contains_key(&333), "the send still waits for its recipient");
    }

    #[test]
    fn a_receipt_of_an_unknown_kind_emits_nothing() {
        for kind in [None, Some(99)] {
            let events = process_one(ContentBody::ReceiptMessage(ReceiptMessage {
                r#type: kind,
                timestamp: vec![444],
            }));
            assert!(events.is_empty(), "kind {kind:?}: unexpected events: {events:?}");
        }
    }

    thread_local! {
        static LOG_LINES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        static MARKS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    struct CountLines;

    impl log::Log for CountLines {
        fn enabled(&self, _: &log::Metadata) -> bool { true }

        fn log(&self, record: &log::Record) {
            LOG_LINES.set(LOG_LINES.get() + 1);
            let line = record.args().to_string();
            if line.starts_with("perf/mark: ") {
                MARKS.with_borrow_mut(|marks| marks.push(line));
            }
        }

        fn flush(&self) {}
    }

    pub(super) fn log_this_thread() {
        static SET: std::sync::Once = std::sync::Once::new();
        SET.call_once(|| log::set_logger(&CountLines).unwrap());
        log::set_max_level(log::LevelFilter::Info);
        LOG_LINES.set(0);
        MARKS.take();
    }

    #[cfg(feature = "timing-marks")]
    pub(super) fn assert_marks(ts: u64, moments: &[&str]) {
        let mut before = 0;
        let marks = MARKS.take();
        assert_eq!(marks.len(), moments.len(), "{marks:?}");
        for (line, moment) in marks.iter().zip(moments) {
            let t: u64 = line.rsplit_once(" t=").unwrap().1.parse().unwrap();
            assert_eq!(*line, format!("perf/mark: {moment} ts={ts} t={t}"));
            assert!(t >= before, "{marks:?}");
            before = t;
        }
    }

    #[cfg(feature = "timing-marks")]
    #[test]
    fn a_message_with_text_is_marked_and_a_receipt_is_not() {
        use presage::libsignal_service::proto::receipt_message::Type as RType;
        log_this_thread();
        process_one(receipt_message(RType::Delivery, &[444]));
        process_one(ContentBody::DataMessage(data_message("", false)));
        assert_marks(0, &[]);
        process_one(ContentBody::DataMessage(data_message("hi", false)));
        assert_marks(test_metadata().timestamp, &["recv-opened", "recv-passed"]);
    }

    #[test]
    fn a_long_receipt_is_read_only_at_its_end_and_logged_once() {
        use presage::libsignal_service::proto::receipt_message::Type as RType;
        log_this_thread();
        let mut listed: Vec<u64> = (1..=49_999).collect();
        listed.push(49_950);
        let events = process_one(receipt_message(RType::Delivery, &listed));
        assert_eq!(LOG_LINES.get(), 2, "one line for the message and one for the receipt");
        match events.as_slice() {
            [Event::DeliveryReceipt { timestamps, .. }] => {
                assert_eq!(timestamps, &(49_901..=49_999).collect::<Vec<u64>>());
            }
            other => panic!("{} unexpected events", other.len()),
        }
    }

    #[test]
    fn read_receipt_emits_nothing() {
        use presage::libsignal_service::proto::receipt_message::Type as RType;
        let mut pending = std::collections::HashMap::new();
        let events = process_one_with_pending(receipt_message(RType::Read, &[444]), &mut pending);
        assert!(events.is_empty(), "unexpected events: {events:?}");
    }

    #[test]
    fn sync_sent_transcript_without_destination_is_dropped() {
        let sm = SyncMessage {
            sent: Some(sync_message::Sent {
                message: Some(data_message("orphan", false)),
                ..Default::default()
            }),
            ..Default::default()
        };
        let events = process_one(ContentBody::SynchronizeMessage(sm));
        assert!(events.is_empty(), "unexpected events: {events:?}");
    }
}
