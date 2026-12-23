mod cmd;
mod refusal;

use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use async_channel::{Receiver, Sender};
use async_executor::LocalExecutor;
pub use cmd::{Cmd, Event};
use futures_lite::future::block_on;
use presage::Manager;
use presage::libsignal_service::configuration::SignalServers;
use presage::libsignal_service::transport;
use presage::manager::Registered;
use presage_store_pddb::PddbStore;
use refusal::RefusalWatch;
use xous_net_bridge::{SyncHttpClient, signal_production_roots};

const WORKER_THREAD: &str = "signal-worker";
const WORKER_STACK_BYTES: usize = 2 * 1024 * 1024;

const FAILURES_UNTIL_OFFLINE: u32 = 20;
const OFFLINE_RETRY_DELAY: Duration = Duration::from_secs(120);
const REFUSED_RETRY_DELAY: Duration = Duration::from_secs(600);
const MAX_RESTART_DELAY: Duration = Duration::from_secs(300);
const SESSION_WRITE_RETRY: Duration = Duration::from_secs(60);

const NOT_LINKED: &str = "not linked yet";
const STOPPED: &str = "Signal has stopped, restart the device";
const NOT_CONNECTED: &str = "not connected to Signal, trying again";
const CONNECTION_ENDED: &str = "the connection ended, trying again";
const LOOKUP_FAILED: &str = "no answer from Signal, try again later";
const INVALID_USERNAME: &str = "this is not a valid username";
const NOT_AN_ACCOUNT: &str = "this is not an account identifier";
const SEND_FAILED: &str = "the message could not be sent";
const SEND_UNCONFIRMED: &str = "not confirmed, it may not have arrived";

pub fn run_signal_worker(store: PddbStore, cmd_rx: Receiver<Cmd>, event_tx: Sender<Event>) -> JoinHandle<()> {
    thread::Builder::new()
        .name(WORKER_THREAD.into())
        .stack_size(WORKER_STACK_BYTES)
        .spawn(move || {
            let http = SyncHttpClient::new(
                signal_production_roots(),
                format!("sigchat/{}", env!("CARGO_PKG_VERSION")),
            );
            worker_main(store, Arc::new(http), cmd_rx, event_tx)
        })
        .expect("spawn signal-worker thread")
}

fn worker_main(
    store: PddbStore,
    http: Arc<dyn transport::HttpClient + Send + Sync>,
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
                        event_tx.clone(),
                    ));
                    break;
                }
                Err(e) => {
                    let msg = format!("{}", e);
                    if msg.contains("not yet registered") || msg.contains("NotYetRegistered") {
                        log::info!("worker: load_registered: not registered yet (first boot)");
                        break;
                    }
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
                Ok(Cmd::Hello) => {
                    if event_tx.send(Event::Pong).await.is_err() {
                        tracing::warn!("event channel dropped while sending Pong; shutting down");
                        break;
                    }
                }
                Ok(Cmd::GetWhoami) => {
                    let outcome = handle_whoami(store.clone()).await;
                    if event_tx.send(Event::Whoami(outcome)).await.is_err() {
                        tracing::warn!("event channel dropped while sending Whoami; shutting down");
                        break;
                    }
                }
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
                    use futures::future::{self, Either};
                    use futures::pin_mut;

                    let (cancel_tx, cancel_rx) = async_channel::bounded::<()>(1);

                    let store_for_link = store.clone();
                    let event_tx_for_link = event_tx.clone();
                    let link_with_cancel = async move {
                        let h = handle_link_device(
                            store_for_link,
                            event_tx_for_link.clone(),
                            device_name,
                        );
                        pin_mut!(h);
                        let cancel = cancel_rx.recv();
                        pin_mut!(cancel);
                        match future::select(h, cancel).await {
                            Either::Left((result, _)) => result,
                            Either::Right((_, _)) => {
                                log::info!("worker/link: cancelled by user");
                                let _ = event_tx_for_link
                                    .send(Event::LinkError("Cancelled".to_string()))
                                    .await;
                                Err(())
                            }
                        }
                    }
                    .fuse();
                    pin_mut!(link_with_cancel);

                    let outcome: Result<Manager<PddbStore, Registered>, ()> = 'race: loop {
                        futures::select_biased! {
                            result = link_with_cancel => break 'race result,
                            cmd = cmd_rx.recv().fuse() => match cmd {
                                Ok(Cmd::LinkCancel) => {
                                    log::info!("worker: LinkCancel during in-flight link");
                                    let _ = cancel_tx.try_send(());
                                }
                                Ok(Cmd::Shutdown) => {
                                    log::info!("worker: Shutdown during in-flight link");
                                    let _ = cancel_tx.try_send(());
                                    let _ = event_tx.send(Event::ShuttingDown).await;
                                    return false;
                                }
                                Ok(Cmd::Logout) => {
                                    log::info!("worker: Logout during in-flight link");
                                    return true;
                                }
                                Ok(_other) => {
                                    log::warn!(
                                        "worker: cmd dropped during in-flight link (UI shouldn't send anything but LinkCancel here)"
                                    );
                                }
                                Err(_) => {
                                    log::info!("worker: cmd channel closed during in-flight link");
                                    let _ = cancel_tx.try_send(());
                                    return false;
                                }
                            }
                        }
                    };
                    drop(cancel_tx);

                    match outcome {
                        Ok(manager) => {
                            cached_account_info =
                                Some(crate::cmd::AccountInfoData::from_manager(&manager));
                            manager_ops = Some(spawn_manager_task(
                                executor,
                                manager,
                                store.clone(),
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
                Ok(Cmd::LinkCancel) => {
                    log::info!("worker: LinkCancel received outside in-flight link; no-op");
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
                Ok(Cmd::SyncContacts) => {
                    log::info!("worker: Cmd::SyncContacts received");
                    let Some(ops) = manager_ops.as_ref() else {
                        log::warn!("worker/sync: not linked");
                        let _ = event_tx
                            .send(Event::SyncError(
                                "not linked yet — send Cmd::LinkDevice first".to_string(),
                            ))
                            .await;
                        continue;
                    };
                    if ops.send(WorkerOp::SyncContacts).await.is_err() {
                        manager_ops = None;
                        let _ = event_tx
                            .send(Event::SyncError("manager task died".to_string()))
                            .await;
                    }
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
                Ok(Cmd::Shutdown) => {
                    let _ = event_tx.send(Event::ShuttingDown).await;
                    break;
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
    SyncContacts,
    ResolveUsername(String),
}

fn spawn_manager_task(
    executor: &'static LocalExecutor<'static>,
    manager: Manager<PddbStore, Registered>,
    store: PddbStore,
    event_tx: Sender<Event>,
) -> Sender<WorkerOp> {
    let (op_tx, op_rx) = async_channel::bounded::<WorkerOp>(8);
    keep_panics_off_the_screen();
    executor.spawn(restart_after_panic(manager, store, event_tx, op_rx)).detach();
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

#[derive(Default)]
struct KeptState {
    receiving: bool,
    fetched_or_failed: std::collections::HashSet<presage::libsignal_service::prelude::Uuid>,
    pending_unconfirmed_sends: std::collections::HashMap<u64, std::time::Instant>,
}

fn restart_delay(panics: u32) -> Duration { Duration::from_secs(1 << panics.min(16)).min(MAX_RESTART_DELAY) }

async fn restart_after_panic(
    manager: Manager<PddbStore, Registered>,
    store: PddbStore,
    event_tx: Sender<Event>,
    op_rx: Receiver<WorkerOp>,
) {
    use futures::FutureExt;

    let mut kept = KeptState::default();
    let mut panics = 0;
    loop {
        let started = std::time::Instant::now();
        let task = manager_task(manager.clone(), store.clone(), event_tx.clone(), op_rx.clone(), &mut kept);
        if std::panic::AssertUnwindSafe(task).catch_unwind().await.is_ok() {
            return;
        }
        panics = if started.elapsed() > MAX_RESTART_DELAY { 1 } else { panics + 1 };
        let delay = restart_delay(panics);
        log::error!("worker: manager_task panicked (panic #{}), restart in {:?}", panics, delay);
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
                Ok(WorkerOp::SyncContacts) => Event::SyncError(reason),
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

async fn manager_task(
    mut manager: Manager<PddbStore, Registered>,
    store: PddbStore,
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
    }

    let mut announced = false;

    let mut consecutive_failures: u32 = 0;

    let mut refusals = RefusalWatch::default();

    let mut offline_reported = false;

    let mut kept_stream = None;

    let mut next_session_write = std::time::Instant::now();

    let mut pending_profile_fetches: Vec<(presage::libsignal_service::prelude::Uuid, [u8; 32])> = Vec::new();

    const PENDING_RECEIPT_GRACE: std::time::Duration = std::time::Duration::from_secs(30);

    const REAUTH_SETTLING_DELAY_MS: u64 = 10_000;

    const RECONNECT_THROTTLE_MS: u64 = 1_000;

    log::info!("worker: manager_task entered");

    'outer: loop {
        if !kept.receiving {
            sweep_expired_pending_sends(&mut kept.pending_unconfirmed_sends, &event_tx).await;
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
                    run_manager_op(
                        &mut manager,
                        op,
                        &event_tx,
                        &mut kept.pending_unconfirmed_sends,
                        PENDING_RECEIPT_GRACE,
                    )
                    .await;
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
            sweep_expired_pending_sends(&mut kept.pending_unconfirmed_sends, &event_tx).await;
            let op = select! {
                op = op_rx.recv().fuse() => Some(op),
                _ = futures_timer::Delay::new(delay).fuse() => None,
            };
            match op {
                Some(Ok(op)) => {
                    run_manager_op(
                        &mut manager,
                        op,
                        &event_tx,
                        &mut kept.pending_unconfirmed_sends,
                        PENDING_RECEIPT_GRACE,
                    )
                    .await;
                }
                Some(Err(_)) => break 'outer,
                None => {}
            }
        } else if consecutive_failures > 0 {
            let base_backoff_ms =
                (1000.0 * 1.5_f64.powi(consecutive_failures as i32 - 1)).min(30_000.0) as u64;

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
            futures_timer::Delay::new(std::time::Duration::from_millis(backoff_ms)).await;
        }

        let opened = match kept_stream.take() {
            Some(s) => Ok(s),
            None => {
                log::info!("worker: manager_task — opening receive_messages stream");
                let opened = manager.receive_messages().await.map(Box::pin);
                if opened.is_ok() {
                    log::info!("worker: manager_task — receive_messages OK");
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
                    announced = false;
                    let _ = event_tx.send(Event::SignalAuthExpired(err_str)).await;
                    continue 'outer;
                }

                if announced || consecutive_failures == 1 {
                    announced = false;
                    let _ = event_tx.send(Event::ReceiveError(NOT_CONNECTED.to_string())).await;
                }
                continue 'outer;
            }
        };

        if !announced {
            log::info!("worker: manager_task — sending ReceiveStarted");
            if event_tx.send(Event::ReceiveStarted).await.is_err() {
                return;
            }
            announced = true;
        }

        let exit: PumpExit = loop {
            sweep_expired_pending_sends(&mut kept.pending_unconfirmed_sends, &event_tx).await;

            select! {
                item = stream.next().fuse() => {
                    match item {
                        Some(item) => {
                            log::info!("worker: stream item received");
                            consecutive_failures = 0;
                            if !process_received(
                                item,
                                &store,
                                &event_tx,
                                &mut pending_profile_fetches,
                                &mut kept.pending_unconfirmed_sends,
                            ).await {
                                return;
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
                                &mut kept.pending_unconfirmed_sends,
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
                    let now = std::time::Instant::now();
                    if store.session_dirty_len() > 0 && now >= next_session_write {
                        match store.flush_sessions() {
                            Ok(n) => log::info!("worker: stream idle 1s, wrote {} session(s)", n),
                            Err(e) => {
                                log::warn!("worker: flush_sessions while idle failed: {}", e);
                                next_session_write = now + SESSION_WRITE_RETRY;
                            }
                        }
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
        }

        if !pending_profile_fetches.is_empty() {
            use presage::libsignal_service::protocol::{Aci, ServiceId};
            use presage::libsignal_service::zkgroup::profiles::ProfileKey;
            use presage::store::ContentsStore;
            let drained: Vec<_> = pending_profile_fetches.drain(..).collect();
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
                announced = false;
                let text = match manager.last_identified_close_code().await {
                    Some(4409) => "this device's link was used elsewhere, still trying".to_string(),
                    _ => CONNECTION_ENDED.to_string(),
                };
                let _ = event_tx.send(Event::ReceiveError(text)).await;
            }
            PumpExit::DrainProfiles => {
                log::info!("worker: manager_task: arrival drain done");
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
    pending_unconfirmed_sends: &mut std::collections::HashMap<u64, std::time::Instant>,
) -> bool {
    use presage::libsignal_service::content::ContentBody;
    use presage::model::messages::Received;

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
                let rtype = RType::try_from(rm.r#type.unwrap_or_default()).unwrap_or(RType::Delivery);
                let sender = content.metadata.sender.service_id_string();
                log::info!(
                    "worker/receipt: type={:?} from={} device={} for_ts={:?}",
                    rtype,
                    presage_store_pddb::log_id(&sender),
                    content.metadata.sender_device,
                    rm.timestamp,
                );
                if rtype == RType::Delivery {
                    for ts in &rm.timestamp {
                        if pending_unconfirmed_sends.remove(ts).is_some() {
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
                    if !rm.timestamp.is_empty() {
                        for ts in &rm.timestamp {
                            log::info!(
                                "worker/receipt: emitting DeliveryReceipt ts={} peer={}",
                                ts,
                                presage_store_pddb::log_id(&sender),
                            );
                        }
                        if event_tx
                            .send(Event::DeliveryReceipt { timestamps: rm.timestamp.clone(), sender })
                            .await
                            .is_err()
                        {
                            return false;
                        }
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
                    dm.body.clone().unwrap_or_default(),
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
                                    dm.body.clone().unwrap_or_default(),
                                    group,
                                    true,
                                    content.metadata.sender.service_id_string(),
                                ),
                                (false, Some(dest)) => {
                                    (dm.body.clone().unwrap_or_default(), None, true, dest)
                                }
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
            let sender_sid = content.metadata.sender.clone();
            let sender = peer;
            let timestamp = content.metadata.timestamp;

            use presage::libsignal_service::prelude::phonenumber::Mode;
            use presage::libsignal_service::protocol::ServiceId;
            use presage::store::ContentsStore;
            let lookup_sid = if outgoing {
                ServiceId::parse_from_service_id_string(&sender)
            } else {
                Some(sender_sid.clone())
            };
            let (sender_phone, sender_name) = match lookup_sid {
                Some(sid) => match store.contact_by_id(&sid).await {
                    Ok(Some(c)) => {
                        let phone =
                            c.phone_number.as_ref().map(|pn| pn.format().mode(Mode::E164).to_string());
                        let name = if c.name.is_empty() { None } else { Some(c.name) };
                        (phone, name)
                    }
                    _ => (None, None),
                },
                None => (None, None),
            };

            if sender_name.is_none() {
                if let ContentBody::DataMessage(dm) = &content.body {
                    if let Some(key_bytes) = dm.profile_key.as_ref() {
                        if key_bytes.len() == 32 {
                            if let presage::libsignal_service::protocol::ServiceId::Aci(aci) = sender_sid {
                                let aci_uuid: presage::libsignal_service::prelude::Uuid = aci.into();
                                let mut bytes = [0u8; 32];
                                bytes.copy_from_slice(key_bytes);
                                pending_profile_fetches.push((aci_uuid, bytes));
                            }
                        }
                    }
                }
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
        Received::QueueEmpty => {
            if let Err(e) = store.flush_sessions() {
                tracing::warn!("flush_sessions on QueueEmpty failed: {e}");
            }
            true
        }
        Received::Contacts => {
            tracing::debug!("contact-sync batch absorbed by store");
            true
        }
    }
}

async fn sweep_expired_pending_sends(
    pending: &mut std::collections::HashMap<u64, std::time::Instant>,
    event_tx: &Sender<Event>,
) {
    if pending.is_empty() {
        return;
    }
    let now = std::time::Instant::now();
    let expired: Vec<u64> =
        pending.iter().filter_map(|(ts, deadline)| if now >= *deadline { Some(*ts) } else { None }).collect();
    for ts in expired {
        pending.remove(&ts);
        log::info!(
            "worker/send: pending ts={} grace expired with no delivery receipt; emitting SendError",
            ts,
        );
        let _ = event_tx
            .send(Event::SendError { reason: SEND_UNCONFIRMED.to_string(), timestamp: Some(ts) })
            .await;
    }
}

async fn run_manager_op(
    manager: &mut Manager<PddbStore, Registered>,
    op: WorkerOp,
    event_tx: &Sender<Event>,
    pending_unconfirmed_sends: &mut std::collections::HashMap<u64, std::time::Instant>,
    pending_grace: std::time::Duration,
) {
    match op {
        WorkerOp::StartReceive => {}
        WorkerOp::Send(send) => {
            handle_send(manager, send, event_tx, pending_unconfirmed_sends, pending_grace).await
        }
        WorkerOp::SyncContacts => handle_sync_contacts(manager, event_tx).await,
        WorkerOp::ResolveUsername(input) => handle_resolve_username(manager, input, event_tx).await,
    }
}

async fn handle_sync_contacts(manager: &mut Manager<PddbStore, Registered>, event_tx: &Sender<Event>) {
    match manager.request_contacts().await {
        Ok(()) => {
            log::info!("worker/sync: request_contacts OK");
            let _ = event_tx.send(Event::SyncComplete).await;
        }
        Err(e) => {
            log::warn!("worker/sync: request_contacts err: {}", e);
            let _ = event_tx.send(Event::SyncError(format!("{}", e))).await;
        }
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

async fn handle_send(
    manager: &mut Manager<PddbStore, Registered>,
    send: InnerSend,
    event_tx: &Sender<Event>,
    pending_unconfirmed_sends: &mut std::collections::HashMap<u64, std::time::Instant>,
    pending_grace: std::time::Duration,
) {
    use futures::FutureExt;
    use presage::libsignal_service::content::ContentBody;
    use presage::libsignal_service::prelude::Uuid;
    use presage::libsignal_service::proto::DataMessage;
    use presage::libsignal_service::protocol::{Aci, ServiceId};
    use presage::store::ContentsStore;

    let timestamp = send.timestamp;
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
    } else if send.recipient.trim().starts_with('+') {
        log::info!("worker/send: recipient is e164; consulting contacts");
        let target = send.recipient.trim();
        let Ok(contacts_iter) = manager.store().contacts().await else {
            log::warn!("worker/send: contacts() returned Err");
            let _ = event_tx
                .send(Event::SendError {
                    reason: "couldn't read contacts store".to_string(),
                    timestamp: Some(timestamp),
                })
                .await;
            return;
        };
        use presage::libsignal_service::prelude::phonenumber::Mode;
        let mut matched: Option<Uuid> = None;
        for contact_res in contacts_iter {
            let Ok(contact) = contact_res else { continue };
            let Some(pn) = contact.phone_number.as_ref() else { continue };
            let pn_str = pn.format().mode(Mode::E164).to_string();
            if pn_str == target {
                matched = Some(contact.uuid);
                break;
            }
        }
        let Some(uuid) = matched else {
            log::warn!("worker/send: no contact matched e164={}", presage_store_pddb::log_id(target));
            let _ = event_tx
                .send(Event::SendError {
                    reason: format!(
                        "phone {} not in contacts (receive a message from them first, or use their ACI UUID)",
                        target
                    ),
                    timestamp: Some(timestamp),
                })
                .await;
            return;
        };
        log::info!("worker/send: e164 resolved -> uuid={}", presage_store_pddb::log_id(&uuid.to_string()));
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

    fn backoff_for(next_attempt: u32) -> std::time::Duration {
        let secs = 1_u64 << (next_attempt as u64).min(5);
        std::time::Duration::from_secs(secs)
    }

    let store_for_batch = manager.store().clone();

    let mut last_err: Option<String> = None;
    for attempt in 1..=SEND_MAX_ATTEMPTS {
        log::info!("worker/send: attempt {}/{} ts={}", attempt, SEND_MAX_ATTEMPTS, timestamp,);

        let batch_guard = match store_for_batch.begin_send_batch() {
            Ok(g) => g,
            Err(e) => {
                log::error!("worker/send: begin_send_batch failed: {}", e);
                let _ = event_tx
                    .send(Event::SendError { reason: SEND_FAILED.to_string(), timestamp: Some(timestamp) })
                    .await;
                return;
            }
        };

        let pipeline_start = std::time::Instant::now();
        log::info!(
            "perf/send: batch_scope_enter ts={} attempt={} buffered={}",
            timestamp,
            attempt,
            batch_guard.as_ref().map(|g| g.buffered_len()).unwrap_or(0)
        );
        let send_fut = std::panic::AssertUnwindSafe(manager.send_message(
            recipient.clone(),
            content_body.clone(),
            timestamp,
        ));
        let outcome = send_fut.catch_unwind().await;
        let pipeline_ms = pipeline_start.elapsed().as_millis() as u64;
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
                let _perf_pre_flush = std::time::Instant::now();
                if let Err(e) = store_for_batch.flush_sessions() {
                    log::warn!("worker/send: flush_sessions inside batch failed: {}", e);
                }
                let _perf_flush_ms = _perf_pre_flush.elapsed().as_millis();

                let _perf_pre_commit = std::time::Instant::now();
                let _perf_buffered_at_commit = batch_guard.as_ref().map(|g| g.buffered_len()).unwrap_or(0);
                if let Some(g) = batch_guard {
                    match g.commit() {
                        Ok(n) => log::info!(
                            "worker/send: batch committed (sessions inside) ts={} (n={})",
                            timestamp,
                            n
                        ),
                        Err(e) => log::warn!("worker/send: batch commit failed ts={}: {}", timestamp, e),
                    }
                }
                let _perf_commit_ms = _perf_pre_commit.elapsed().as_millis();
                log::info!(
                    "perf/send: batch_scope_commit ts={} attempt={} buffered_at_commit={} flush_sessions_ms={} commit_ms={}",
                    timestamp,
                    attempt,
                    _perf_buffered_at_commit,
                    _perf_flush_ms,
                    _perf_commit_ms
                );
                log::info!(
                    "worker/send: SendComplete ts={} cause=server-accept (attempt {})",
                    timestamp,
                    attempt
                );
                log::info!(
                    "perf/cold-send: END ts={} attempt={} handle_send_total_ms={}",
                    timestamp,
                    attempt,
                    _perf_handle_send_start.elapsed().as_millis()
                );
                let _ = event_tx.send(Event::SendComplete { timestamp }).await;
                return;
            }
            Ok(Err(e)) => {
                let msg = format!("{e}");
                log::warn!("worker/send: attempt {} Err: {}", attempt, msg);
                let retryable = msg.to_lowercase().contains("websocket closing");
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
                    last_err = Some(msg);
                    continue;
                }
                if retryable {
                    let deadline = std::time::Instant::now() + pending_grace;
                    pending_unconfirmed_sends.insert(timestamp, deadline);
                    log::info!(
                        "worker/send: ts={} retries exhausted with WsClosing-shaped error; \
                         deferring SendError for {:?} pending delivery receipt",
                        timestamp,
                        pending_grace,
                    );
                    let _ = last_err.replace(msg);
                    return;
                }
                let _ = event_tx
                    .send(Event::SendError { reason: SEND_FAILED.to_string(), timestamp: Some(timestamp) })
                    .await;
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
                let _ = event_tx
                    .send(Event::SendError { reason: SEND_FAILED.to_string(), timestamp: Some(timestamp) })
                    .await;
                return;
            }
        }
    }

    let reason = last_err.unwrap_or_else(|| "send retry loop exhausted".to_string());
    log::warn!("worker/send: all {} attempts failed; last={}", SEND_MAX_ATTEMPTS, reason);
    let _ = event_tx
        .send(Event::SendError {
            reason: format!("retried {} times: {}", SEND_MAX_ATTEMPTS, reason),
            timestamp: Some(timestamp),
        })
        .await;
}

async fn handle_whoami(store: PddbStore) -> Result<String, String> {
    match Manager::load_registered(store).await {
        Ok(manager) => {
            let data = manager.registration_data();
            Ok(format!(
                "phone={} aci={} pni={}",
                data.phone_number, data.service_ids.aci, data.service_ids.pni
            ))
        }
        Err(e) => Err(format!("{e}")),
    }
}

#[cfg(test)]
mod account_test;
#[cfg(test)]
mod send_test;

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    const CHAN_CAP: usize = 16;

    fn spawn() -> (Sender<Cmd>, Receiver<Event>, JoinHandle<()>) {
        let (cmd_tx, cmd_rx) = async_channel::bounded(CHAN_CAP);
        let (event_tx, event_rx) = async_channel::bounded(CHAN_CAP);
        let store = PddbStore::with_mock_backend();
        let handle = run_signal_worker(store, cmd_rx, event_tx);
        (cmd_tx, event_rx, handle)
    }

    #[test]
    fn hello_pong_round_trip() {
        let (cmd_tx, event_rx, handle) = spawn();
        cmd_tx.send_blocking(Cmd::Hello).unwrap();
        let evt = event_rx.recv_blocking().unwrap();
        assert!(matches!(evt, Event::Pong));

        cmd_tx.send_blocking(Cmd::Shutdown).unwrap();
        let evt = event_rx.recv_blocking().unwrap();
        assert!(matches!(evt, Event::ShuttingDown));
        handle.join().unwrap();
    }

    #[test]
    fn whoami_returns_error_on_empty_store() {
        let (cmd_tx, event_rx, handle) = spawn();
        cmd_tx.send_blocking(Cmd::GetWhoami).unwrap();
        let evt = event_rx.recv_blocking().unwrap();
        match evt {
            Event::Whoami(Err(_)) => {}
            other => panic!("unexpected event: {other:?}"),
        }
        cmd_tx.send_blocking(Cmd::Shutdown).unwrap();
        let _ = event_rx.recv_blocking();
        handle.join().unwrap();
    }

    #[test]
    fn sweep_expired_pending_sends_emits_send_error_for_expired_entries_only() {
        use std::collections::HashMap;
        use std::time::{Duration, Instant};

        let (event_tx, event_rx) = async_channel::bounded::<Event>(8);
        let mut pending: HashMap<u64, Instant> = HashMap::new();
        let now = Instant::now();
        pending.insert(100, now - Duration::from_secs(1));
        pending.insert(200, now + Duration::from_secs(60));
        pending.insert(300, now - Duration::from_millis(1));

        futures::executor::block_on(super::sweep_expired_pending_sends(&mut pending, &event_tx));

        let mut got_ts: Vec<u64> = Vec::new();
        while let Ok(e) = event_rx.try_recv() {
            match e {
                Event::SendError { timestamp: Some(ts), .. } => got_ts.push(ts),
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

        cmd_tx.send_blocking(Cmd::SyncContacts).unwrap();
        match event_rx.recv_blocking().unwrap() {
            Event::SyncError(reason) => {
                assert!(reason.contains("not linked"), "reason: {reason}")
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

        cmd_tx.send_blocking(Cmd::Shutdown).unwrap();
        let _ = event_rx.recv_blocking();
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
        let handle = run_signal_worker(PddbStore::new(backend), cmd_rx, event_tx);

        cmd_tx.send_blocking(Cmd::LinkDevice { device_name: "test".to_string() }).unwrap();
        match event_rx.recv_blocking().unwrap() {
            Event::StaleStoreDetected => {}
            other => panic!("unexpected event: {other:?}"),
        }

        cmd_tx.send_blocking(Cmd::Hello).unwrap();
        assert!(matches!(event_rx.recv_blocking().unwrap(), Event::Pong));

        cmd_tx.send_blocking(Cmd::Shutdown).unwrap();
        let _ = event_rx.recv_blocking();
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
        cmd_tx.send_blocking(Cmd::Hello).unwrap();
        assert!(matches!(event_rx.recv_blocking().unwrap(), Event::Pong));
        drop(cmd_tx);
        let _ = event_rx.recv_blocking();
        handle.join().unwrap();
    }

    use presage::libsignal_service::content::{
        Content, ContentBody, DataMessage, GroupContextV2, Metadata, SyncMessage, sync_message,
    };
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

    fn process_one_with_pending(
        body: ContentBody,
        pending: &mut std::collections::HashMap<u64, std::time::Instant>,
    ) -> Vec<Event> {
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

    fn receipt_message(
        rtype: presage::libsignal_service::proto::receipt_message::Type,
        ts: &[u64],
    ) -> ContentBody {
        let mut rm = presage::libsignal_service::proto::ReceiptMessage::default();
        rm.r#type = Some(rtype as i32);
        rm.timestamp = ts.to_vec();
        ContentBody::ReceiptMessage(rm)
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
        pending.insert(333u64, Instant::now() + Duration::from_secs(30));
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
