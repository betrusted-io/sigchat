//! Message-request state and the pending-message buffer
//! (ignore/plan-message-requests.md; ISSUES r5 row 16).
//!
//! Two pieces live here:
//!
//! - The per-thread request-state record, cached in RAM and
//!   persisted one key per thread uuid in the `signal.request_state`
//!   PDDB dict (plan section 5.2): value is a single byte, one of
//!   Pending / Accepted / Rejected. The dict rides the same
//!   [`KvBackend`] the worker's presage store writes through, so on
//!   hardware it lands in the real PDDB and in hosted mode it shares
//!   the worker's in-RAM mock.
//! - The in-RAM pending buffer (plan section 4.2): the messages of a
//!   Pending thread, held outside `MessageStore` because
//!   `push_incoming` is exactly what the gate is not calling yet.
//!
//! TODO(msgreq durability): the pending buffer is RAM-only, so a
//! restart during Pending keeps the request itself (the state dict
//! survives) but loses the message preview until the sender is
//! accepted and new traffic arrives. The maintainer accepted this
//! gap on 2026-08-15 (plan section 7, decision 8); the bodies are
//! still recoverable from `signal.threads.<hash>` (plan 5.1), and
//! the fix is tied to issue #2's PDDB history hydration. The
//! matching comment block sits above `MessageStore` (store.rs).
//!
//! Grandfathering (first boot with the feature): the dict starts
//! empty, so every pre-existing thread is grandfathered lazily, at
//! its next inbound message, by [`gate_decision`]: any thread that
//! already has an outgoing message (as visible to the app, i.e. the
//! RAM store's history this session including sync-sent transcripts;
//! PDDB history is not hydrated yet, issue #2) is Accepted
//! implicitly, and a pure-inbound thread becomes Pending, surfacing
//! once as a request. See the gate site in main.rs
//! (`deliver_message`) for the caller-side half of this contract.
//!
//! # Security
//!
//! The pending buffer holds plaintext bodies and sender labels, the
//! same tier as `MessageStore` (they crossed the libsignal decrypt
//! boundary in the worker). Do not log buffer contents; the state
//! dict itself carries only uuids and one state byte.

use std::collections::HashMap;
use std::sync::Arc;

use presage_store_pddb::KvBackend;
use uuid::Uuid;

use crate::dialogue::{SendStatus, ThreadMessage};

/// The PDDB dict holding one request-state byte per thread uuid
/// (key: the uuid in simple 32-hex form, same scheme as the app's
/// chat-side `thread_key`).
pub const DICT_REQUEST_STATE: &str = "signal.request_state";

/// Cap on buffered messages per Pending thread, mirroring
/// `INBOX_CAPACITY` (plan section 4.2: a spam burst before a
/// decision must not grow unbounded). Oldest rows evict first;
/// `PendingRequest::total_seen` keeps the honest count for the
/// info modal.
pub const PENDING_BUFFER_CAP: usize = crate::INBOX_CAPACITY;

/// A thread's message-request decision state. Persisted as one byte
/// in [`DICT_REQUEST_STATE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestState {
    /// First contact seen, no decision yet: messages accumulate in
    /// the pending buffer, nothing reaches `MessageStore`.
    Pending,
    /// The user accepted (dpad RIGHT, a compose into the thread, a
    /// sync-sent transcript, or a self-initiated exemption): the
    /// thread behaves like any other from then on.
    Accepted,
    /// The user deleted the request (dpad DOWN). Signal's Delete
    /// semantics, not Block (plan section 7, decision 2): a later
    /// message from the same sender starts a fresh request.
    Rejected,
}

impl RequestState {
    fn to_byte(self) -> &'static [u8] {
        match self {
            RequestState::Pending => b"P",
            RequestState::Accepted => b"A",
            RequestState::Rejected => b"R",
        }
    }

    fn from_bytes(v: &[u8]) -> Option<Self> {
        match v {
            b"P" => Some(RequestState::Pending),
            b"A" => Some(RequestState::Accepted),
            b"R" => Some(RequestState::Rejected),
            _ => None,
        }
    }
}

/// What the `Event::Message` gate should do with one inbound
/// message (plan section 4.2's three cases).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateOutcome {
    /// Accepted thread: `push_incoming` exactly as before the gate
    /// existed.
    Deliver,
    /// No decision recorded but the thread is exempt (the user
    /// initiated it: an outgoing message exists, or it was created
    /// via F3): record Accepted, then deliver. This is also the
    /// grandfathering path for pre-feature threads with outgoing
    /// history.
    DeliverNewlyAccepted,
    /// First contact (or a fresh request after a Rejected thread's
    /// sender tries again, plan 4.2): record Pending and buffer the
    /// message; nothing reaches `MessageStore`, no vibe.
    GatePending,
}

/// The pure gate rule (plan sections 4.1 and 4.2), split from
/// [`RequestStore`] so the whole decision table is unit-testable
/// with no backend. `self_initiated` is "the user started this
/// thread": any outgoing message visible in the RAM store
/// (`MessageStore::is_self_initiated`), which covers both the
/// section 4.1 exemption and the outgoing-history half of
/// grandfathering.
///
/// A recorded Pending never short-circuits to accept here even when
/// `self_initiated` flips true later: the accept paths (RIGHT,
/// compose, sync-sent) are explicit, so a surfaced request is only
/// resolved by a real user-visible action.
pub fn gate_decision(state: Option<RequestState>, self_initiated: bool) -> GateOutcome {
    match state {
        Some(RequestState::Accepted) => GateOutcome::Deliver,
        Some(RequestState::Pending) => GateOutcome::GatePending,
        // None: first contact. Rejected: Delete semantics, a new
        // message starts a fresh request (plan 7, decision 2).
        Some(RequestState::Rejected) | None => {
            if self_initiated {
                GateOutcome::DeliverNewlyAccepted
            } else {
                GateOutcome::GatePending
            }
        }
    }
}

/// One buffered inbound message awaiting a request decision. The
/// fields `push_incoming` will need on accept, nothing more.
#[derive(Debug, Clone)]
pub struct PendingMsg {
    pub author_label: String,
    pub body: String,
    pub timestamp: u64,
    pub group: bool,
}

impl PendingMsg {
    /// View as a `ThreadMessage` for the shared thread-row renderer
    /// (`row_for`): incoming, unread, `Sent` like any inbound row.
    pub fn to_thread_message(&self, uuid: Uuid) -> ThreadMessage {
        ThreadMessage {
            uuid,
            author_label: self.author_label.clone(),
            body: self.body.clone(),
            timestamp: self.timestamp,
            outgoing: false,
            status: SendStatus::Sent,
            read: false,
            group: self.group,
        }
    }
}

/// One Pending thread's buffered messages plus the requester facts
/// the UP info modal surfaces (plan section 4.4).
#[derive(Debug, Clone)]
pub struct PendingRequest {
    /// Buffered messages, arrival order, capped at
    /// [`PENDING_BUFFER_CAP`] (oldest evicted).
    pub msgs: Vec<PendingMsg>,
    /// Timestamp of the first message that opened this request
    /// (server time, same base as message timestamps).
    pub first_contact_ms: u64,
    /// The sender's phone number if any envelope carried one;
    /// unknown senders usually have none.
    pub phone: Option<String>,
    /// Messages received while Pending, including any the cap
    /// evicted, so the info modal's count stays honest.
    pub total_seen: u32,
}

impl PendingRequest {
    /// Latest activity, for recency interleaving on the overview
    /// (plan section 7, decision 4).
    pub fn last_ts(&self) -> u64 {
        self.msgs.last().map(|m| m.timestamp).unwrap_or(self.first_contact_ms)
    }

    /// Whether any buffered message carried GV2 group context: a
    /// group request, whose compose path stays blocked (group send
    /// is unsupported) without resolving the request.
    pub fn is_group(&self) -> bool { self.msgs.iter().any(|m| m.group) }
}

/// The request-state store: RAM cache of `signal.request_state`
/// plus the per-thread pending buffers. All mutations persist the
/// state byte through the backend before returning; the buffers are
/// RAM-only (module doc, TODO(msgreq durability)).
pub struct RequestStore {
    backend: Arc<dyn KvBackend>,
    states: HashMap<Uuid, RequestState>,
    pending: HashMap<Uuid, PendingRequest>,
    /// Whether the dict has been read into `states`. Loading is
    /// lazy and retried until it succeeds, because on hardware the
    /// PDDB may not be mounted yet when the app constructs this
    /// (messages cannot arrive before the worker's store is up, and
    /// that requires the mount, so the first gate decision always
    /// sees a loaded cache in practice).
    loaded: bool,
}

impl RequestStore {
    pub fn new(backend: Arc<dyn KvBackend>) -> Self {
        Self { backend, states: HashMap::new(), pending: HashMap::new(), loaded: false }
    }

    /// Populate the RAM cache from the dict once; on backend error,
    /// stay unloaded and retry on the next call (see `loaded`).
    fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        let keys = match self.backend.list_keys(DICT_REQUEST_STATE) {
            Ok(keys) => keys,
            Err(e) => {
                log::warn!("sigchat/msgreq: request_state list failed ({}); retrying later", e);
                return;
            }
        };
        for k in keys {
            let uuid = match Uuid::parse_str(&k) {
                Ok(u) => u,
                Err(_) => {
                    log::warn!("sigchat/msgreq: request_state key {:?} is not a uuid; ignored", k);
                    continue;
                }
            };
            match self.backend.get(DICT_REQUEST_STATE, &k) {
                Ok(Some(v)) => match RequestState::from_bytes(&v) {
                    Some(s) => {
                        self.states.insert(uuid, s);
                    }
                    None => log::warn!(
                        "sigchat/msgreq: request_state value for {} unrecognized; treated as absent",
                        presage_store_pddb::log_id(&k)
                    ),
                },
                Ok(None) => {}
                Err(e) => {
                    log::warn!("sigchat/msgreq: request_state read failed ({}); retrying later", e);
                    return; // partial cache is fine; re-walk next call
                }
            }
        }
        self.loaded = true;
    }

    fn persist(&mut self, uuid: Uuid, state: RequestState) {
        self.states.insert(uuid, state);
        let key = uuid.simple().to_string();
        if let Err(e) = self.backend.put(DICT_REQUEST_STATE, &key, state.to_byte()) {
            // RAM state stays correct for this session; only
            // durability across a restart is at risk. Say so.
            log::warn!(
                "sigchat/msgreq: request_state persist failed for {} ({}); state is RAM-only this session",
                presage_store_pddb::log_id(&key),
                e
            );
        }
    }

    /// The recorded decision for `uuid`, if any (loads the dict on
    /// first use).
    pub fn state(&mut self, uuid: Uuid) -> Option<RequestState> {
        self.ensure_loaded();
        self.states.get(&uuid).copied()
    }

    /// Cache-only Pending check for match guards and render paths
    /// (`&self` on purpose: match guards cannot take `&mut`). Before
    /// the first `state()` call of a session this reads false, which
    /// is correct for every caller: the pending buffer is RAM-only,
    /// so nothing can be on screen as a request before a message has
    /// been through the gate (which loads the cache).
    pub fn is_pending(&self, uuid: Uuid) -> bool {
        matches!(self.states.get(&uuid), Some(RequestState::Pending))
    }

    /// Record the self-initiated exemption (plan 4.1, decision 3):
    /// a thread the user started (F3 new-message, an outgoing send,
    /// a sync-sent transcript) is Accepted implicitly. Never
    /// overrides Pending: a surfaced request resolves only through
    /// an explicit accept or delete. Returns whether state changed.
    pub fn note_exempt(&mut self, uuid: Uuid, cause: &str) -> bool {
        self.ensure_loaded();
        match self.states.get(&uuid) {
            Some(RequestState::Accepted) | Some(RequestState::Pending) => false,
            Some(RequestState::Rejected) | None => {
                self.persist(uuid, RequestState::Accepted);
                log::info!(
                    "sigchat/msgreq: uuid={} state=accepted cause={}",
                    presage_store_pddb::log_id(&uuid.to_string()),
                    cause
                );
                true
            }
        }
    }

    /// Gate case three (plan 4.2): record Pending (fresh first
    /// contact, or a Rejected sender trying again) and buffer the
    /// message, evicting the oldest past [`PENDING_BUFFER_CAP`].
    pub fn buffer_pending(&mut self, uuid: Uuid, mut msg: PendingMsg, phone: Option<String>) {
        self.ensure_loaded();
        // Same rule as `MessageStore::push_incoming`: a later message
        // from a sender this thread has already resolved arrives with
        // the raw uuid again (no second ContactResolved is coming), so
        // adopt the name the buffer already holds. Same-ACI only.
        if crate::dialogue::looks_like_raw_uuid(&msg.author_label) {
            if let Some(known) = self.pending.get(&uuid).and_then(|p| {
                p.msgs
                    .iter()
                    .rev()
                    .find(|m| !crate::dialogue::looks_like_raw_uuid(&m.author_label))
                    .map(|m| m.author_label.clone())
            }) {
                msg.author_label = known;
            }
        }
        if self.states.get(&uuid) != Some(&RequestState::Pending) {
            self.persist(uuid, RequestState::Pending);
        }
        let entry = self.pending.entry(uuid).or_insert_with(|| PendingRequest {
            msgs: Vec::new(),
            first_contact_ms: msg.timestamp,
            phone: None,
            total_seen: 0,
        });
        if entry.phone.is_none() {
            entry.phone = phone;
        }
        entry.total_seen = entry.total_seen.saturating_add(1);
        if entry.msgs.len() >= PENDING_BUFFER_CAP {
            entry.msgs.remove(0);
        }
        entry.msgs.push(msg);
    }

    /// Accept: persist Accepted, drain and return the buffered
    /// messages (arrival order) for the caller to `push_incoming`.
    /// The state byte is written before the drain so a crash between
    /// the two leaves the safe state (accepted; the preview is
    /// recoverable from `signal.threads` once issue #2 lands).
    pub fn accept(&mut self, uuid: Uuid) -> Vec<PendingMsg> {
        self.ensure_loaded();
        self.persist(uuid, RequestState::Accepted);
        self.pending.remove(&uuid).map(|p| p.msgs).unwrap_or_default()
    }

    /// Delete the request (plan decision 2: Signal's Delete, not
    /// Block): persist Rejected and drop the buffer. Nothing is
    /// added to any blocklist; the same sender messaging again later
    /// produces a fresh request (see [`gate_decision`]).
    pub fn reject(&mut self, uuid: Uuid) {
        self.ensure_loaded();
        self.persist(uuid, RequestState::Rejected);
        self.pending.remove(&uuid);
    }

    /// Rename buffered messages still carrying a raw uuid as their
    /// author label, once the worker resolves that sender's profile
    /// name. The store-side twin is
    /// `MessageStore::resolve_author_labels`, which cannot see these
    /// rows: a Pending thread's messages are deliberately outside
    /// `MessageStore`, so without this a request that surfaced before
    /// its profile fetch returned would keep the uuid label for the
    /// life of the request and then carry it into the store on
    /// accept, permanently. Observed exactly that way on the
    /// 2026-08-16 live run (ignore/tmp-r5/r5-02..r5-05, where Alice
    /// read `uuid:caa0817c` through accept). Returns whether anything
    /// changed, because posts capture their text at post time and the
    /// caller must repost the surface for a rename to be visible.
    pub fn resolve_author_labels(&mut self, uuid: Uuid, name: &str) -> bool {
        let Some(p) = self.pending.get_mut(&uuid) else { return false };
        let mut touched = false;
        for m in p.msgs.iter_mut() {
            if crate::dialogue::looks_like_raw_uuid(&m.author_label) {
                m.author_label = name.to_string();
                touched = true;
            }
        }
        touched
    }

    /// The buffered request for `uuid`, if Pending with a live
    /// buffer this session.
    pub fn pending(&self, uuid: Uuid) -> Option<&PendingRequest> { self.pending.get(&uuid) }

    /// Every thread with a live pending buffer, for the overview's
    /// request rows. Unordered; the overview sorts by recency.
    pub fn pending_threads(&self) -> impl Iterator<Item = (Uuid, &PendingRequest)> {
        self.pending.iter().map(|(u, p)| (*u, p))
    }

    /// Full reset (logout / auth-expired / conflicting-device): drop
    /// the RAM cache and buffers and delete the dict, so a future
    /// account never inherits this one's decisions.
    pub fn wipe(&mut self) {
        self.states.clear();
        self.pending.clear();
        if let Err(e) = self.backend.delete_dict(DICT_REQUEST_STATE) {
            log::warn!("sigchat/msgreq: request_state wipe failed ({})", e);
        }
        // Post-wipe emptiness is the truth; no reload needed.
        self.loaded = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use presage_store_pddb::MockBackend;

    fn uuid_a() -> Uuid { Uuid::from_u128(0x0123_4567_89ab_cdef_0011_2233_4455_6677) }
    fn uuid_b() -> Uuid { Uuid::from_u128(0xf0f0_f0f0_f0f0_f0f0_f0f0_f0f0_f0f0_f0f0) }

    fn msg(body: &str, ts: u64) -> PendingMsg {
        PendingMsg { author_label: "Mallory".into(), body: body.into(), timestamp: ts, group: false }
    }

    fn store_over(backend: &Arc<MockBackend>) -> RequestStore {
        // Arc<MockBackend> unsize-coerces to Arc<dyn KvBackend> at
        // the argument position.
        RequestStore::new(backend.clone())
    }

    fn fresh() -> RequestStore { store_over(&Arc::new(MockBackend::new())) }

    // ---- late name resolution on a buffered request (row 14) ----

    #[test]
    fn resolve_author_labels_renames_uuid_shaped_labels_only() {
        let mut r = fresh();
        let raw = uuid_a().to_string(); // dashed 36-char form
        let mut m1 = msg("first", 100);
        m1.author_label = raw.clone();
        let m2 = msg("second", 200); // already "Mallory"
        r.buffer_pending(uuid_a(), m1, None);
        r.buffer_pending(uuid_a(), m2, None);
        assert!(r.resolve_author_labels(uuid_a(), "Alice"), "a uuid label was renamed");
        let labels: Vec<_> =
            r.pending(uuid_a()).unwrap().msgs.iter().map(|m| m.author_label.clone()).collect();
        assert_eq!(labels, vec!["Alice", "Mallory"], "a real name is never overwritten");
    }

    #[test]
    fn a_later_buffered_message_adopts_the_resolved_name() {
        let mut r = fresh();
        let raw = uuid_a().to_string();
        let mut m1 = msg("first", 100);
        m1.author_label = raw.clone();
        r.buffer_pending(uuid_a(), m1, None);
        r.resolve_author_labels(uuid_a(), "Alice");
        let mut m2 = msg("second", 200);
        m2.author_label = raw;
        r.buffer_pending(uuid_a(), m2, None);
        let labels: Vec<_> =
            r.pending(uuid_a()).unwrap().msgs.iter().map(|m| m.author_label.clone()).collect();
        assert_eq!(labels, vec!["Alice", "Alice"]);
    }

    #[test]
    fn resolve_author_labels_reports_no_change_when_nothing_matches() {
        let mut r = fresh();
        r.buffer_pending(uuid_a(), msg("hi", 100), None);
        assert!(!r.resolve_author_labels(uuid_a(), "Alice"), "no uuid-shaped label to rename");
        assert!(!r.resolve_author_labels(uuid_b(), "Bob"), "unknown thread");
    }

    #[test]
    fn a_renamed_request_carries_the_name_into_the_store_on_accept() {
        // The failure this guards: on the 2026-08-16 live run the
        // uuid label survived accept and stuck to the thread.
        let mut r = fresh();
        let mut m = msg("hi", 100);
        m.author_label = uuid_a().to_string();
        r.buffer_pending(uuid_a(), m, None);
        r.resolve_author_labels(uuid_a(), "Alice");
        let drained = r.accept(uuid_a());
        assert_eq!(drained[0].author_label, "Alice");
    }

    // ---- the gate decision table (plan 4.1 / 4.2) ----

    #[test]
    fn gate_accepted_delivers() {
        assert_eq!(gate_decision(Some(RequestState::Accepted), false), GateOutcome::Deliver);
        assert_eq!(gate_decision(Some(RequestState::Accepted), true), GateOutcome::Deliver);
    }

    #[test]
    fn gate_first_contact_goes_pending() {
        // Grandfathering, pure-inbound half: a thread with no state
        // and no outgoing history becomes a request.
        assert_eq!(gate_decision(None, false), GateOutcome::GatePending);
    }

    #[test]
    fn gate_self_initiated_exemption_skips_the_gate() {
        // Plan 4.1 / decision 3, and grandfathering's outgoing-
        // history half: any thread with an outgoing message is
        // Accepted implicitly.
        assert_eq!(gate_decision(None, true), GateOutcome::DeliverNewlyAccepted);
    }

    #[test]
    fn gate_pending_stays_pending_and_buffers() {
        assert_eq!(gate_decision(Some(RequestState::Pending), false), GateOutcome::GatePending);
        // Even with outgoing history: a surfaced request resolves
        // only through the explicit accept paths.
        assert_eq!(gate_decision(Some(RequestState::Pending), true), GateOutcome::GatePending);
    }

    #[test]
    fn gate_rejected_sender_returning_is_a_fresh_request() {
        // Delete semantics (plan decision 2): no blocklist, so the
        // same sender messaging again starts over as first contact.
        assert_eq!(gate_decision(Some(RequestState::Rejected), false), GateOutcome::GatePending);
    }

    #[test]
    fn gate_rejected_thread_the_user_then_initiates_is_accepted() {
        assert_eq!(gate_decision(Some(RequestState::Rejected), true), GateOutcome::DeliverNewlyAccepted);
    }

    // ---- state transitions through the store ----

    #[test]
    fn buffer_pending_records_pending_and_buffers_the_message() {
        let mut s = fresh();
        s.buffer_pending(uuid_a(), msg("hi", 100), None);
        assert_eq!(s.state(uuid_a()), Some(RequestState::Pending));
        assert!(s.is_pending(uuid_a()));
        let p = s.pending(uuid_a()).unwrap();
        assert_eq!(p.msgs.len(), 1);
        assert_eq!(p.first_contact_ms, 100);
        assert_eq!(p.total_seen, 1);
        assert_eq!(p.last_ts(), 100);
    }

    #[test]
    fn accept_persists_and_drains_in_arrival_order() {
        // The RIGHT / compose accept path: state flips to Accepted
        // and the buffer drains once, in order.
        let mut s = fresh();
        s.buffer_pending(uuid_a(), msg("one", 100), None);
        s.buffer_pending(uuid_a(), msg("two", 200), None);
        let drained = s.accept(uuid_a());
        assert_eq!(drained.iter().map(|m| m.timestamp).collect::<Vec<_>>(), vec![100, 200]);
        assert_eq!(s.state(uuid_a()), Some(RequestState::Accepted));
        assert!(!s.is_pending(uuid_a()));
        assert!(s.pending(uuid_a()).is_none(), "buffer drained");
        assert!(s.accept(uuid_a()).is_empty(), "second accept drains nothing");
        // Subsequent messages deliver normally.
        assert_eq!(gate_decision(s.state(uuid_a()), false), GateOutcome::Deliver);
    }

    #[test]
    fn reject_persists_drops_the_buffer_and_the_next_message_starts_fresh() {
        // The DOWN path. Both confirm answers land here (the block
        // half raises Not Implemented upstream and changes nothing).
        let mut s = fresh();
        s.buffer_pending(uuid_a(), msg("spam", 100), None);
        s.reject(uuid_a());
        assert_eq!(s.state(uuid_a()), Some(RequestState::Rejected));
        assert!(s.pending(uuid_a()).is_none(), "buffer dropped, overview row gone");
        // The same sender tries again: fresh first contact, and a
        // new Pending record replaces the Rejected one.
        assert_eq!(gate_decision(s.state(uuid_a()), false), GateOutcome::GatePending);
        s.buffer_pending(uuid_a(), msg("hello again", 300), None);
        assert_eq!(s.state(uuid_a()), Some(RequestState::Pending));
        assert_eq!(s.pending(uuid_a()).unwrap().first_contact_ms, 300);
    }

    #[test]
    fn buffer_caps_and_total_seen_stays_honest() {
        let mut s = fresh();
        for i in 0..(PENDING_BUFFER_CAP as u64 + 2) {
            s.buffer_pending(uuid_a(), msg(&format!("m{}", i), 100 + i), None);
        }
        let p = s.pending(uuid_a()).unwrap();
        assert_eq!(p.msgs.len(), PENDING_BUFFER_CAP);
        assert_eq!(p.msgs[0].body, "m2", "oldest evicted first");
        assert_eq!(p.total_seen, PENDING_BUFFER_CAP as u32 + 2);
        assert_eq!(p.first_contact_ms, 100, "first-contact time survives eviction");
    }

    #[test]
    fn first_phone_seen_is_kept() {
        let mut s = fresh();
        s.buffer_pending(uuid_a(), msg("a", 1), None);
        s.buffer_pending(uuid_a(), msg("b", 2), Some("+15550001111".into()));
        s.buffer_pending(uuid_a(), msg("c", 3), Some("+15559999999".into()));
        assert_eq!(s.pending(uuid_a()).unwrap().phone.as_deref(), Some("+15550001111"));
    }

    #[test]
    fn note_exempt_accepts_fresh_and_rejected_but_never_pending() {
        let mut s = fresh();
        assert!(s.note_exempt(uuid_a(), "test"), "no state: accepted");
        assert_eq!(s.state(uuid_a()), Some(RequestState::Accepted));
        assert!(!s.note_exempt(uuid_a(), "test"), "already accepted: no-op");
        s.reject(uuid_b());
        assert!(s.note_exempt(uuid_b(), "test"), "rejected + user initiates: accepted");
        let mut s2 = fresh();
        s2.buffer_pending(uuid_a(), msg("hi", 1), None);
        assert!(!s2.note_exempt(uuid_a(), "test"), "a surfaced request is never auto-accepted");
        assert_eq!(s2.state(uuid_a()), Some(RequestState::Pending));
    }

    #[test]
    fn group_flag_surfaces_on_the_request() {
        let mut s = fresh();
        let mut m = msg("party?", 1);
        m.group = true;
        s.buffer_pending(uuid_a(), m, None);
        assert!(s.pending(uuid_a()).unwrap().is_group());
        s.buffer_pending(uuid_b(), msg("dm", 2), None);
        assert!(!s.pending(uuid_b()).unwrap().is_group());
    }

    // ---- persistence round trip (signal.request_state) ----

    #[test]
    fn states_round_trip_across_reinstantiation() {
        // The restart story: a new RequestStore over the same
        // backend sees every decision, while the pending buffer,
        // RAM-only by decision 8, comes back empty.
        let backend = Arc::new(MockBackend::new());
        let mut a = store_over(&backend);
        a.buffer_pending(uuid_a(), msg("hi", 100), None);
        a.accept(uuid_a());
        a.buffer_pending(uuid_b(), msg("spam", 200), None);
        let mut b = store_over(&backend);
        assert_eq!(b.state(uuid_a()), Some(RequestState::Accepted));
        assert_eq!(b.state(uuid_b()), Some(RequestState::Pending));
        assert!(b.pending(uuid_b()).is_none(), "preview buffer is RAM-only (decision 8)");
        // And the gate honors the reloaded states with an empty RAM
        // store (no self-initiated history after a reboot).
        assert_eq!(gate_decision(b.state(uuid_a()), false), GateOutcome::Deliver);
        assert_eq!(gate_decision(b.state(uuid_b()), false), GateOutcome::GatePending);
    }

    #[test]
    fn rejected_round_trips_too() {
        let backend = Arc::new(MockBackend::new());
        let mut a = store_over(&backend);
        a.buffer_pending(uuid_a(), msg("x", 1), None);
        a.reject(uuid_a());
        let mut b = store_over(&backend);
        assert_eq!(b.state(uuid_a()), Some(RequestState::Rejected));
    }

    #[test]
    fn dict_key_is_the_simple_uuid_form() {
        let backend = Arc::new(MockBackend::new());
        let mut s = store_over(&backend);
        s.note_exempt(uuid_a(), "test");
        let keys = backend.list_keys(DICT_REQUEST_STATE).unwrap();
        assert_eq!(keys, vec![uuid_a().simple().to_string()]);
        assert_eq!(backend.get(DICT_REQUEST_STATE, &keys[0]).unwrap().unwrap(), b"A".to_vec());
    }

    #[test]
    fn unrecognized_state_byte_reads_as_absent() {
        let backend = Arc::new(MockBackend::new());
        backend.put(DICT_REQUEST_STATE, &uuid_a().simple().to_string(), b"X").unwrap();
        let mut s = store_over(&backend);
        assert_eq!(s.state(uuid_a()), None, "junk value never blocks or accepts anyone");
    }

    #[test]
    fn wipe_clears_ram_and_dict() {
        let backend = Arc::new(MockBackend::new());
        let mut a = store_over(&backend);
        a.buffer_pending(uuid_a(), msg("hi", 1), None);
        a.accept(uuid_b());
        a.wipe();
        assert_eq!(a.state(uuid_a()), None);
        assert!(a.pending(uuid_a()).is_none());
        let mut b = store_over(&backend);
        assert_eq!(b.state(uuid_a()), None);
        assert_eq!(b.state(uuid_b()), None);
    }
}
