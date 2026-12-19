//! In-RAM message store: the single mutation funnel for xas's
//! message and conversation state.
//!
//! Every change to the message buffer or the derived dialogue
//! summaries goes through one [`MessageStore`] method — eviction,
//! summary rebuild, and read-state transitions live here and only
//! here. `gam_app.rs` holds a `MessageStore` and never touches the
//! underlying vectors directly. This is the seam the PDDB-backed
//! history (issue #2) will slot into: the future load path hydrates
//! through the same methods, and the write path mirrors mutations to
//! the worker without the UI growing new state-management sites.
//!
//! The data shapes ([`ThreadMessage`], [`DialogueSummary`]) stay in
//! [`crate::dialogue`], which module-documents itself as the
//! persistence-side schema.
//!
//! # Security
//!
//! Holds plaintext message bodies and sender labels (PII or higher —
//! they crossed the libsignal decrypt boundary in the worker). The
//! derived `Debug` on the element types is not redacting; do not log
//! store contents. SecretBox wrapping of bodies is tracked in issue
//! #37, item 3.

use std::collections::{HashMap, HashSet};

use uuid::Uuid;

use crate::dialogue::{
    DialogueSummary, SendStatus, ThreadMessage, apply_username_hints, looks_like_raw_uuid, rebuild_summaries,
};

// TODO(msgreq durability): message requests landed (crate::msgreq,
// ignore/plan-message-requests.md). Pending-thread message previews
// live only in the RAM pending buffer (msgreq::RequestStore) and are
// lost on restart, while the request decision itself persists in the
// signal.request_state PDDB dict. The maintainer accepted this gap
// for the first cut on 2026-08-15 (plan section 7, decision 8). It
// must be fixed once PDDB history hydration (issue #2) exists, by
// rehydrating the Pending preview from signal.threads the same way
// accepted history will be.
/// Bounded in-RAM message buffer plus the per-conversation summary
/// cache derived from it.
///
/// Capacity semantics: [`Self::push_incoming`] and
/// [`Self::push_outgoing_pending`] evict the oldest message (index
/// 0, insertion order) when the buffer is at or above capacity —
/// one eviction per push, matching the pre-extraction behavior.
/// [`Self::seed`] deliberately bypasses the cap (hosted-mode mock
/// data seeds more rows than `INBOX_CAPACITY`; see its doc).
pub struct MessageStore {
    messages: Vec<ThreadMessage>,
    dialogues: Vec<DialogueSummary>,
    /// Explicit per-thread display titles (group names resolved from
    /// the groups store). Wins over the author-label derivation in
    /// `rebuild_summaries`.
    thread_titles: HashMap<Uuid, String>,
    /// Usernames the user typed to start a New Chat lookup, keyed by
    /// the uuid the lookup resolved to. Labels a conversation before
    /// its first message exists, when `resolve_author_labels` has no
    /// row to touch yet. Weaker than a contact/profile name resolved
    /// from a real message: see `dialogue::apply_username_hints`.
    peer_usernames: HashMap<Uuid, String>,
    /// Phone numbers seen on a peer's envelopes, keyed by their ACI.
    /// Best effort by nature: a sealed-sender message carries no
    /// number, so this stays empty for peers who only ever reach us
    /// that way. The status line shows whatever is known and omits
    /// what is not (ISSUES r11 row 45).
    peer_phones: HashMap<Uuid, String>,
    /// Threads with at least one outgoing message this session (a
    /// compose here, or a sync-sent transcript from the phone). The
    /// message-request gate's self-initiated exemption
    /// (ignore/plan-message-requests.md 4.1, decision 3): messaging
    /// someone first means their replies never gate. Recording it on
    /// the outgoing push paths is the plan-approved store change.
    /// Survives eviction on purpose (a set, not a message scan): the
    /// exemption must not expire because the outgoing row aged out
    /// of the bounded buffer.
    self_initiated: HashSet<Uuid>,
    capacity: usize,
}

impl MessageStore {
    pub fn new(capacity: usize) -> Self {
        Self {
            messages: Vec::with_capacity(capacity),
            dialogues: Vec::new(),
            thread_titles: HashMap::new(),
            peer_usernames: HashMap::new(),
            peer_phones: HashMap::new(),
            self_initiated: HashSet::new(),
            capacity,
        }
    }

    // ---- read surface ----

    /// Per-conversation summaries, newest-activity first.
    pub fn dialogues(&self) -> &[DialogueSummary] { &self.dialogues }

    /// Messages belonging to one conversation, insertion order.
    /// Takes `Uuid` by value (it's `Copy`) so the returned iterator
    /// captures no borrow of the caller's uuid.
    pub fn thread_messages(&self, uuid: Uuid) -> impl Iterator<Item = &ThreadMessage> {
        self.messages.iter().filter(move |m| m.uuid == uuid)
    }

    /// Sum of unread counts across all conversations (Home header).
    pub fn total_unread(&self) -> u32 { self.dialogues.iter().map(|d| d.unread_count).sum() }

    /// Whether `uuid`'s conversation is group-tagged (any message in
    /// it carried GV2 group context). Gate for the compose/send
    /// path: sends can only address a single contact today.
    pub fn is_group_thread(&self, uuid: Uuid) -> bool {
        self.dialogues.iter().any(|d| d.uuid == uuid && d.is_group)
    }

    /// The username hint recorded for `uuid` via
    /// [`Self::set_peer_username`], if any. Exposed so a caller can
    /// label a conversation before its first message creates a
    /// dialogue summary (a brand-new New Chat thread has no summary
    /// until something is sent or received).
    pub fn peer_username(&self, uuid: Uuid) -> Option<&str> {
        self.peer_usernames.get(&uuid).map(|s| s.as_str())
    }

    /// The phone number seen on this peer's envelopes, if any ever
    /// carried one.
    pub fn peer_phone(&self, uuid: Uuid) -> Option<&str> {
        self.peer_phones.get(&uuid).map(|s| s.as_str())
    }

    /// Record a phone number observed on a peer's envelope. First
    /// writer wins, so a later sealed-sender message cannot erase a
    /// number we already learned.
    pub fn set_peer_phone(&mut self, uuid: Uuid, phone: &str) {
        self.peer_phones.entry(uuid).or_insert_with(|| phone.to_string());
    }

    /// The explicit display title recorded for `uuid` via
    /// [`Self::set_thread_title`], if any. Lets a Pending group
    /// request (whose messages are not in this store yet) still
    /// label its overview row with the resolved group name.
    pub fn thread_title(&self, uuid: Uuid) -> Option<&str> {
        self.thread_titles.get(&uuid).map(|s| s.as_str())
    }

    /// Whether the user has ever sent into this thread this session
    /// (any outgoing message: a compose, or a sync-sent transcript).
    /// The message-request gate's self-initiated exemption, and the
    /// outgoing-history half of grandfathering (see
    /// `crate::msgreq::gate_decision`): visibility is this session's
    /// RAM history only, since PDDB history hydration does not exist
    /// yet (issue #2, module doc above).
    pub fn is_self_initiated(&self, uuid: Uuid) -> bool { self.self_initiated.contains(&uuid) }

    // ---- mutation funnel ----

    /// A real name already known for this sender, from an earlier
    /// message of the same thread (newest first). Used to relabel a
    /// later message that arrives with only the raw uuid.
    ///
    /// Identity safety: the candidate comes from another *incoming*
    /// message keyed by the same ACI, never from message bodies and
    /// never from another thread, so this cannot attach one sender's
    /// name to another's message.
    fn known_incoming_label(&self, uuid: Uuid) -> Option<String> {
        self.messages
            .iter()
            .rev()
            .find(|m| m.uuid == uuid && !m.outgoing && !looks_like_raw_uuid(&m.author_label))
            .map(|m| m.author_label.clone())
    }

    /// Append an inbound message (unread, `SendStatus::Sent`),
    /// evicting the oldest row first if the buffer is full. `group`
    /// tags a message that carried GV2 group context (see
    /// [`ThreadMessage::group`]).
    pub fn push_incoming(
        &mut self,
        uuid: Uuid,
        author_label: String,
        body: String,
        timestamp: u64,
        group: bool,
    ) {
        // The worker resolves a sender's profile once per boot and
        // announces it with a single ContactResolved. Messages that
        // arrive AFTER that carry the raw uuid again (the envelope has
        // no name in it), and no second ContactResolved ever comes to
        // repair them, so without this the second message from a peer
        // reads "uuid:caa0817c" even though the first reads "Alice".
        // Seen on camera in the R5 v5 recording: thread render line
        // header="uuid:caa0817c (09:56Z):" on Alice's second message
        // (ignore/demo/hosted-run.log, 2026-08-16).
        let author_label = if looks_like_raw_uuid(&author_label) {
            self.known_incoming_label(uuid).unwrap_or(author_label)
        } else {
            author_label
        };
        self.evict_if_full();
        self.messages.push(ThreadMessage {
            uuid,
            author_label,
            body,
            timestamp,
            outgoing: false,
            status: SendStatus::Sent,
            read: false,
            group,
        });
        self.rebuild();
    }

    /// Append a sync-sent transcript: this account's own message,
    /// sent from the linked phone and observed here. Already accepted
    /// by the server, so it lands as `SendStatus::Sent` and read.
    pub fn push_synced_outgoing(&mut self, uuid: Uuid, body: String, timestamp: u64, group: bool) {
        self.self_initiated.insert(uuid);
        self.evict_if_full();
        self.messages.push(ThreadMessage {
            uuid,
            author_label: "You".to_string(),
            body,
            timestamp,
            outgoing: true,
            status: SendStatus::Sent,
            read: true,
            group,
        });
        self.rebuild();
    }

    /// Append an optimistic outbound message (`SendStatus::Pending`,
    /// author `"You"`, read), evicting the oldest row first if the
    /// buffer is full. The caller matches later worker events back to
    /// this row by `timestamp`. Also records the thread as
    /// self-initiated, the plan-approved anchor for the
    /// message-request gate exemption (plan 4.1, decision 3).
    pub fn push_outgoing_pending(&mut self, uuid: Uuid, body: String, timestamp: u64) {
        self.self_initiated.insert(uuid);
        self.evict_if_full();
        self.messages.push(ThreadMessage {
            uuid,
            author_label: "You".to_string(),
            body,
            timestamp,
            outgoing: true,
            status: SendStatus::Pending,
            read: true,
            // Compose into a group thread is blocked upstream
            // (`gam_app` reply-block); outgoing rows are 1:1 only.
            group: false,
        });
        self.rebuild();
    }

    /// Flip the newest outgoing row with `timestamp` to `Sent`: the
    /// Signal server accepted the send (`Event::SendComplete`),
    /// which is acceptance, not delivery. A late `SendComplete` must
    /// never demote a row the wire has already moved past, so
    /// `Delivered` and `Failed` rows are left untouched (the match
    /// still counts). Returns whether a row matched.
    pub fn mark_send_sent(&mut self, timestamp: u64) -> bool {
        let matched = self.messages.iter_mut().rev().find(|m| m.outgoing && m.timestamp == timestamp);
        match matched {
            Some(m) => {
                if m.status == SendStatus::Pending {
                    m.status = SendStatus::Sent;
                    self.rebuild();
                }
                true
            }
            None => false,
        }
    }

    /// Flip the newest outgoing row with `timestamp` to `Delivered`:
    /// a Signal DELIVERY receipt named this timestamp
    /// (`Event::DeliveryReceipt`). Promotes from any prior state,
    /// including `Failed` — a receipt arriving after the WsClosing
    /// grace window expired proves the message landed after all.
    /// Returns whether a row matched (callers log the no-match case:
    /// a worker event for a send we hold no optimistic row for).
    pub fn mark_send_delivered(&mut self, timestamp: u64) -> bool {
        self.set_outgoing_status(timestamp, SendStatus::Delivered)
    }

    /// Thread uuid of the newest outgoing row with `timestamp`, for
    /// the `sigchat/mark:` log lines (wave-3 verification,
    /// ignore/notes-r4-marks.md section 6 item 5).
    pub fn outgoing_thread(&self, timestamp: u64) -> Option<Uuid> {
        self.messages.iter().rev().find(|m| m.outgoing && m.timestamp == timestamp).map(|m| m.uuid)
    }

    /// Flip the newest outgoing row with `timestamp` to `Failed`.
    /// Returns whether a row matched.
    pub fn mark_send_failed(&mut self, timestamp: u64) -> bool {
        self.set_outgoing_status(timestamp, SendStatus::Failed)
    }

    /// Mark every message in `uuid`'s conversation read. Rebuilds
    /// summaries only when something actually changed (re-entering an
    /// already-read thread stays cheap).
    pub fn mark_thread_read(&mut self, uuid: Uuid) {
        let mut changed = false;
        for m in self.messages.iter_mut() {
            if m.uuid == uuid && !m.read {
                m.read = true;
                changed = true;
            }
        }
        if changed {
            self.rebuild();
        }
    }

    /// Replace UUID-shaped author labels for `uuid` with the resolved
    /// contact `name` (late `Event::ContactResolved`). Outgoing rows
    /// are untouched ("You" doesn't look like a raw UUID). Returns
    /// whether anything changed so the caller can re-render.
    pub fn resolve_author_labels(&mut self, uuid: Uuid, name: &str) -> bool {
        let mut touched = false;
        for m in self.messages.iter_mut() {
            if m.uuid == uuid && looks_like_raw_uuid(&m.author_label) {
                m.author_label = name.to_string();
                touched = true;
            }
        }
        if touched {
            self.rebuild();
        }
        touched
    }

    /// Drop all messages and summaries (logout / auth-expired /
    /// conflicting-device wipe).
    pub fn clear(&mut self) {
        self.messages.clear();
        self.dialogues.clear();
        self.thread_titles.clear();
        self.peer_usernames.clear();
        self.peer_phones.clear();
        self.self_initiated.clear();
    }

    /// Bulk-load rows, then rebuild once. **Bypasses the capacity
    /// cap** — used by the hosted-mode mock seeder, which populates
    /// more rows than `INBOX_CAPACITY` so Home/Thread rendering can
    /// be exercised with a realistic conversation list. (The cap
    /// applies to live pushes; a future PDDB hydration path will
    /// come with its own pagination story per issue #2.)
    pub fn seed(&mut self, rows: impl IntoIterator<Item = ThreadMessage>) {
        for m in rows {
            // Keep the self-initiated ledger consistent with seeded
            // history so the mock device gates the way a real one
            // with that history would.
            if m.outgoing {
                self.self_initiated.insert(m.uuid);
            }
            self.messages.push(m);
        }
        self.rebuild();
    }

    // ---- internals ----

    fn evict_if_full(&mut self) {
        if self.messages.len() >= self.capacity {
            self.messages.remove(0);
        }
    }

    fn set_outgoing_status(&mut self, timestamp: u64, status: SendStatus) -> bool {
        let matched = self.messages.iter_mut().rev().find(|m| m.outgoing && m.timestamp == timestamp);
        match matched {
            Some(m) => {
                m.status = status;
                self.rebuild();
                true
            }
            None => false,
        }
    }

    fn rebuild(&mut self) {
        self.dialogues = rebuild_summaries(&self.messages, &self.thread_titles);
        apply_username_hints(&mut self.dialogues, &self.peer_usernames);
    }

    /// Record a thread's display title (a resolved group name).
    /// Returns true when this changed the stored title, in which case
    /// the summaries were rebuilt and the caller should repaint.
    pub fn set_thread_title(&mut self, uuid: Uuid, title: &str) -> bool {
        if title.is_empty() || self.thread_titles.get(&uuid).map(|t| t.as_str()) == Some(title) {
            return false;
        }
        self.thread_titles.insert(uuid, title.to_string());
        self.rebuild();
        true
    }

    /// Record the username the user typed to start a New Chat lookup
    /// that resolved to `uuid`. Labels the conversation in the
    /// overview and thread status line before any message has been
    /// exchanged with this peer, which `resolve_author_labels` cannot
    /// do (it only rewrites existing message rows). A contact or
    /// profile name resolved from a real message always outranks this
    /// (see `dialogue::apply_username_hints`). Returns true when this
    /// changed the stored hint, in which case the summaries were
    /// rebuilt and the caller should repaint.
    pub fn set_peer_username(&mut self, uuid: Uuid, name: &str) -> bool {
        if name.is_empty() || self.peer_usernames.get(&uuid).map(|n| n.as_str()) == Some(name) {
            return false;
        }
        self.peer_usernames.insert(uuid, name.to_string());
        self.rebuild();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAP: usize = 5;

    fn uuid_a() -> Uuid { Uuid::from_u128(0x0123_4567_89ab_cdef_0011_2233_4455_6677) }
    fn uuid_b() -> Uuid { Uuid::from_u128(0xf0f0_f0f0_f0f0_f0f0_f0f0_f0f0_f0f0_f0f0) }

    fn store() -> MessageStore { MessageStore::new(CAP) }

    #[test]
    fn starts_empty() {
        let s = store();
        assert!(s.dialogues().is_empty());
        assert_eq!(s.total_unread(), 0);
        assert_eq!(s.thread_messages(uuid_a()).count(), 0);
    }

    #[test]
    fn push_incoming_creates_unread_dialogue() {
        let mut s = store();
        s.push_incoming(uuid_a(), "Alice".into(), "hello".into(), 100, false);
        assert_eq!(s.dialogues().len(), 1);
        assert_eq!(s.dialogues()[0].display_name, "Alice");
        assert_eq!(s.dialogues()[0].unread_count, 1);
        assert_eq!(s.total_unread(), 1);
        let msgs: Vec<_> = s.thread_messages(uuid_a()).collect();
        assert_eq!(msgs.len(), 1);
        assert!(!msgs[0].outgoing);
        assert_eq!(msgs[0].status, SendStatus::Sent);
        assert!(!msgs[0].read);
    }

    #[test]
    fn push_outgoing_is_pending_read_and_labeled_you() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "ping".into(), 200);
        let msgs: Vec<_> = s.thread_messages(uuid_a()).collect();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].outgoing);
        assert_eq!(msgs[0].author_label, "You");
        assert_eq!(msgs[0].status, SendStatus::Pending);
        assert!(msgs[0].read);
        assert_eq!(s.total_unread(), 0);
        assert_eq!(s.dialogues()[0].last_msg_status, SendStatus::Pending);
    }

    #[test]
    fn push_synced_outgoing_is_sent_read_and_labeled_you() {
        let mut s = store();
        s.push_synced_outgoing(uuid_a(), "from the phone".into(), 300, false);
        let msgs: Vec<_> = s.thread_messages(uuid_a()).collect();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].outgoing);
        assert_eq!(msgs[0].author_label, "You");
        assert_eq!(msgs[0].status, SendStatus::Sent);
        assert!(msgs[0].read);
        assert_eq!(s.total_unread(), 0);
        assert!(s.dialogues()[0].last_msg_outgoing);
    }

    #[test]
    fn eviction_drops_oldest_at_capacity() {
        let mut s = store();
        for i in 0..CAP as u64 {
            s.push_incoming(uuid_a(), "Alice".into(), format!("m{}", i), 100 + i, false);
        }
        assert_eq!(s.thread_messages(uuid_a()).count(), CAP);
        // One more evicts exactly the oldest (m0), not more.
        s.push_incoming(uuid_a(), "Alice".into(), "overflow".into(), 999, false);
        let msgs: Vec<_> = s.thread_messages(uuid_a()).collect();
        assert_eq!(msgs.len(), CAP);
        assert_eq!(msgs[0].body, "m1");
        assert_eq!(msgs.last().unwrap().body, "overflow");
    }

    #[test]
    fn eviction_applies_to_outgoing_pushes_too() {
        let mut s = store();
        for i in 0..CAP as u64 {
            s.push_incoming(uuid_a(), "Alice".into(), format!("m{}", i), 100 + i, false);
        }
        s.push_outgoing_pending(uuid_b(), "reply".into(), 999);
        assert_eq!(s.thread_messages(uuid_a()).count() + s.thread_messages(uuid_b()).count(), CAP);
    }

    // ---- the delivery ladder (ISSUES r4 rows 5/6) ----
    //
    // `SendComplete` means Signal server acceptance and maps to
    // `Sent`; only a DELIVERY receipt (`Event::DeliveryReceipt`)
    // makes a row `Delivered`. These pin the walk and its guards.

    #[test]
    fn send_complete_then_delivery_receipt_walks_sending_sent_delivered() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "Ping heard, pong".into(), 500);
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Pending);
        assert!(s.mark_send_sent(500), "SendComplete finds the row");
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Sent);
        assert_eq!(s.dialogues()[0].last_msg_status, SendStatus::Sent);
        assert!(s.mark_send_delivered(500), "DeliveryReceipt finds the row");
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Delivered);
        assert_eq!(s.dialogues()[0].last_msg_status, SendStatus::Delivered);
    }

    #[test]
    fn late_send_complete_cannot_demote_a_delivered_row() {
        // The receipt can beat the SendComplete when the send future
        // is slow (the WsClosing grace path emits both, receipt
        // first confirmed the pending map). A late `sent` must not
        // walk the ladder backwards.
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert!(s.mark_send_delivered(500));
        assert!(s.mark_send_sent(500), "still counts as matched");
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Delivered);
    }

    #[test]
    fn send_complete_does_not_overwrite_a_failed_row() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert!(s.mark_send_failed(500));
        assert!(s.mark_send_sent(500), "still counts as matched");
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Failed);
    }

    #[test]
    fn delivery_receipt_promotes_a_failed_row() {
        // Grace window expired (row marked Failed), then the DELIVERY
        // receipt arrived anyway: the message landed, say so.
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert!(s.mark_send_failed(500));
        assert!(s.mark_send_delivered(500));
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Delivered);
    }

    #[test]
    fn mark_send_sent_returns_false_without_match() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert!(!s.mark_send_sent(501));
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Pending);
    }

    #[test]
    fn outgoing_thread_resolves_the_row_uuid() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert_eq!(s.outgoing_thread(500), Some(uuid_a()));
        assert_eq!(s.outgoing_thread(501), None);
    }

    #[test]
    fn mark_send_delivered_matches_newest_row_with_timestamp() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert!(s.mark_send_delivered(500));
        let msgs: Vec<_> = s.thread_messages(uuid_a()).collect();
        assert_eq!(msgs[0].status, SendStatus::Delivered);
        assert_eq!(s.dialogues()[0].last_msg_status, SendStatus::Delivered);
    }

    #[test]
    fn mark_send_delivered_returns_false_without_match() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert!(!s.mark_send_delivered(501));
        // No-match must not touch existing rows.
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Pending);
    }

    #[test]
    fn mark_send_failed_flips_status_and_summary() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert!(s.mark_send_failed(500));
        assert_eq!(s.dialogues()[0].last_msg_status, SendStatus::Failed);
    }

    #[test]
    fn send_status_match_ignores_incoming_rows_with_same_timestamp() {
        let mut s = store();
        s.push_incoming(uuid_a(), "Alice".into(), "in".into(), 500, false);
        assert!(!s.mark_send_delivered(500));
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Sent);
    }

    #[test]
    fn send_status_match_picks_newest_of_duplicate_timestamps() {
        // Two optimistic sends stamped in the same millisecond: the
        // rev-scan must update the newest row, matching the
        // pre-extraction `iter_mut().rev().find(...)` behavior.
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "first".into(), 500);
        s.push_outgoing_pending(uuid_a(), "second".into(), 500);
        assert!(s.mark_send_delivered(500));
        let msgs: Vec<_> = s.thread_messages(uuid_a()).collect();
        assert_eq!(msgs[0].status, SendStatus::Pending, "older row untouched");
        assert_eq!(msgs[1].status, SendStatus::Delivered, "newest row updated");
    }

    #[test]
    fn mark_thread_read_clears_unread_for_that_thread_only() {
        let mut s = store();
        s.push_incoming(uuid_a(), "Alice".into(), "a1".into(), 100, false);
        s.push_incoming(uuid_a(), "Alice".into(), "a2".into(), 200, false);
        s.push_incoming(uuid_b(), "Bob".into(), "b1".into(), 300, false);
        assert_eq!(s.total_unread(), 3);
        s.mark_thread_read(uuid_a());
        assert_eq!(s.total_unread(), 1);
        let bob = s.dialogues().iter().find(|d| d.uuid == uuid_b()).unwrap();
        assert_eq!(bob.unread_count, 1);
    }

    #[test]
    fn mark_thread_read_idempotent() {
        let mut s = store();
        s.push_incoming(uuid_a(), "Alice".into(), "a1".into(), 100, false);
        s.mark_thread_read(uuid_a());
        s.mark_thread_read(uuid_a());
        assert_eq!(s.total_unread(), 0);
    }

    // ISSUES r9 row 40, the maintainer's question ("why does it say 1
    // unread when Precursor1 messages"): the badge was never Bob's
    // pending message request (a request is buffered outside
    // MessageStore and contributes zero to total_unread by
    // construction, see push_incoming's absence from msgreq's buffer
    // path). It was Alice's: her second message arrived while her
    // thread was already open on screen, was appended live by
    // push_incoming (unread by default), and nothing ever called
    // mark_thread_read again for it. The fix is
    // deliver_message's live-append branch now calling
    // mark_thread_read right after the append, guarded by
    // `should_mark_read_on_deliver` (main.rs) so it never fires for a
    // pending request view. These two tests pin the store-level
    // effect of that fix; `should_mark_read_on_deliver`'s own tests
    // (main.rs) pin the guard that decides when to call it.

    #[test]
    fn live_append_to_the_open_thread_stays_read() {
        let mut s = store();
        s.push_incoming(uuid_a(), "Alice".into(), "hi".into(), 100, false);
        s.mark_thread_read(uuid_a()); // the thread is opened on screen
        assert_eq!(s.total_unread(), 0);
        // Alice's second message arrives while her thread is still
        // the one on screen: deliver_message's live-append branch
        // both appends the row and marks the thread read again.
        s.push_incoming(uuid_a(), "Alice".into(), "you there?".into(), 200, false);
        s.mark_thread_read(uuid_a());
        assert_eq!(s.total_unread(), 0, "a message live-appended into the open thread must not stay unread");
    }

    #[test]
    fn without_the_live_append_read_call_a_second_message_stays_unread() {
        // The bug's exact shape, reproduced directly: this is
        // `live_append_to_the_open_thread_stays_read` minus the
        // second `mark_thread_read` call, so it fails the moment that
        // call is dropped from deliver_message and stops being a
        // silent regression.
        let mut s = store();
        s.push_incoming(uuid_a(), "Alice".into(), "hi".into(), 100, false);
        s.mark_thread_read(uuid_a());
        s.push_incoming(uuid_a(), "Alice".into(), "you there?".into(), 200, false);
        assert_eq!(s.total_unread(), 1, "reproduces the r9 row 40 bug shape before the live-append fix");
    }

    #[test]
    fn a_later_message_adopts_the_name_the_thread_already_resolved() {
        // The R5 v5 recording caught this on camera: Alice's first
        // message resolved to "Alice", her second arrived with the raw
        // uuid, and no second ContactResolved ever comes to fix it.
        let mut s = store();
        let raw = uuid_a().to_string();
        s.push_incoming(uuid_a(), raw.clone(), "first".into(), 100, false);
        assert!(s.resolve_author_labels(uuid_a(), "Alice"));
        s.push_incoming(uuid_a(), raw, "second".into(), 200, false);
        let msgs: Vec<_> = s.thread_messages(uuid_a()).collect();
        assert_eq!(msgs[1].author_label, "Alice", "later message adopts the resolved name");
        assert_eq!(s.dialogues()[0].display_name, "Alice", "and the overview row follows");
    }

    #[test]
    fn an_unresolved_thread_keeps_the_uuid_label() {
        // No name is known yet, so nothing is invented.
        let mut s = store();
        let raw = uuid_a().to_string();
        s.push_incoming(uuid_a(), raw.clone(), "first".into(), 100, false);
        s.push_incoming(uuid_a(), raw.clone(), "second".into(), 200, false);
        assert_eq!(s.thread_messages(uuid_a()).nth(1).unwrap().author_label, raw);
    }

    #[test]
    fn one_peers_name_never_leaks_onto_another_peers_message() {
        let mut s = store();
        s.push_incoming(uuid_a(), uuid_a().to_string(), "hi".into(), 100, false);
        s.resolve_author_labels(uuid_a(), "Alice");
        let raw_b = uuid_b().to_string();
        s.push_incoming(uuid_b(), raw_b.clone(), "hello".into(), 200, false);
        assert_eq!(
            s.thread_messages(uuid_b()).next().unwrap().author_label,
            raw_b,
            "a different ACI keeps its own label"
        );
    }

    #[test]
    fn peer_phone_round_trips_and_first_writer_wins() {
        // A sealed-sender message carries no number, so a later
        // envelope without one must not erase what we already learned
        // (ISSUES r11 row 45).
        let mut s = store();
        assert_eq!(s.peer_phone(uuid_a()), None);
        s.set_peer_phone(uuid_a(), "+15555550100");
        assert_eq!(s.peer_phone(uuid_a()), Some("+15555550100"));
        s.set_peer_phone(uuid_a(), "+10000000000");
        assert_eq!(s.peer_phone(uuid_a()), Some("+15555550100"), "first writer wins");
        assert_eq!(s.peer_phone(uuid_b()), None, "kept per peer");
    }

    #[test]
    fn resolve_author_labels_rewrites_uuid_shaped_labels_only() {
        let mut s = store();
        let raw = uuid_a().to_string(); // dashed 36-char form
        s.push_incoming(uuid_a(), raw, "hi".into(), 100, false);
        s.push_outgoing_pending(uuid_a(), "yo".into(), 200);
        assert!(s.resolve_author_labels(uuid_a(), "Alice"));
        let msgs: Vec<_> = s.thread_messages(uuid_a()).collect();
        assert_eq!(msgs[0].author_label, "Alice");
        assert_eq!(msgs[1].author_label, "You", "outgoing label untouched");
        assert_eq!(s.dialogues()[0].display_name, "Alice");
    }

    #[test]
    fn resolve_author_labels_no_op_on_named_labels() {
        let mut s = store();
        s.push_incoming(uuid_a(), "Alice".into(), "hi".into(), 100, false);
        assert!(!s.resolve_author_labels(uuid_a(), "Alicia"));
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().author_label, "Alice");
    }

    #[test]
    fn clear_wipes_messages_and_dialogues() {
        let mut s = store();
        s.push_incoming(uuid_a(), "Alice".into(), "hi".into(), 100, false);
        s.clear();
        assert!(s.dialogues().is_empty());
        assert_eq!(s.thread_messages(uuid_a()).count(), 0);
        assert_eq!(s.total_unread(), 0);
    }

    #[test]
    fn push_incoming_group_tags_summary() {
        let mut s = store();
        s.push_incoming(uuid_a(), "Bob".into(), "party is off".into(), 100, true);
        s.push_incoming(uuid_b(), "Alice".into(), "hi".into(), 200, false);
        let group = s.dialogues().iter().find(|d| d.uuid == uuid_a()).unwrap();
        let dm = s.dialogues().iter().find(|d| d.uuid == uuid_b()).unwrap();
        assert!(group.is_group);
        assert!(!dm.is_group);
    }

    #[test]
    fn seed_bypasses_capacity_and_rebuilds_once() {
        let mut s = store();
        let rows: Vec<ThreadMessage> = (0..(CAP as u64 + 5))
            .map(|i| ThreadMessage {
                uuid: uuid_a(),
                author_label: "Alice".into(),
                body: format!("m{}", i),
                timestamp: 100 + i,
                outgoing: false,
                status: SendStatus::Sent,
                read: false,
                group: false,
            })
            .collect();
        s.seed(rows);
        assert_eq!(s.thread_messages(uuid_a()).count(), CAP + 5);
        assert_eq!(s.dialogues().len(), 1);
        assert_eq!(s.total_unread(), (CAP + 5) as u32);
    }

    #[test]
    fn set_peer_username_labels_a_thread_with_no_incoming_messages_yet() {
        // The New Chat by username flow: the user types a username,
        // it resolves to a uuid, and the first message they send is
        // outgoing. resolve_author_labels has no raw-uuid row to
        // rewrite here (there are no incoming messages at all), so
        // the username hint is the only thing that can label the row.
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "hi".into(), 100);
        assert!(s.dialogues()[0].display_name.starts_with("uuid:"));
        assert!(s.set_peer_username(uuid_a(), "swordfish99"));
        assert_eq!(s.dialogues()[0].display_name, "swordfish99");
    }

    #[test]
    fn set_peer_username_yields_to_a_later_resolved_contact_name() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "hi".into(), 100);
        s.set_peer_username(uuid_a(), "swordfish99");
        s.push_incoming(uuid_a(), "Alice".into(), "hello back".into(), 200, false);
        assert_eq!(s.dialogues()[0].display_name, "Alice");
    }

    #[test]
    fn set_peer_username_no_op_on_empty_or_repeated_name() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "hi".into(), 100);
        assert!(!s.set_peer_username(uuid_a(), ""));
        assert!(s.set_peer_username(uuid_a(), "swordfish99"));
        assert!(!s.set_peer_username(uuid_a(), "swordfish99"), "repeated identical name is a no-op");
    }

    #[test]
    fn clear_wipes_peer_username_hints() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "hi".into(), 100);
        s.set_peer_username(uuid_a(), "swordfish99");
        s.clear();
        s.push_outgoing_pending(uuid_a(), "hi again".into(), 200);
        assert!(s.dialogues()[0].display_name.starts_with("uuid:"), "hint must not survive clear()");
    }

    // ---- self-initiated ledger (message-request exemption,
    // ignore/plan-message-requests.md 4.1, decision 3) ----

    #[test]
    fn push_outgoing_pending_marks_self_initiated() {
        let mut s = store();
        assert!(!s.is_self_initiated(uuid_a()));
        s.push_outgoing_pending(uuid_a(), "hi".into(), 100);
        assert!(s.is_self_initiated(uuid_a()));
        assert!(!s.is_self_initiated(uuid_b()), "per thread, not global");
    }

    #[test]
    fn push_synced_outgoing_marks_self_initiated() {
        // A transcript of our own phone-side send counts: the thread
        // has an outgoing message, so replies never gate.
        let mut s = store();
        s.push_synced_outgoing(uuid_a(), "from the phone".into(), 100, false);
        assert!(s.is_self_initiated(uuid_a()));
    }

    #[test]
    fn incoming_alone_is_not_self_initiated() {
        let mut s = store();
        s.push_incoming(uuid_a(), "Alice".into(), "hi".into(), 100, false);
        assert!(!s.is_self_initiated(uuid_a()));
    }

    #[test]
    fn self_initiated_survives_eviction_of_the_outgoing_row() {
        // The exemption is a ledger, not a message scan: the
        // outgoing row aging out of the bounded buffer must not
        // turn the peer's replies into a request.
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "first".into(), 1);
        for i in 0..CAP as u64 {
            s.push_incoming(uuid_b(), "Bob".into(), format!("m{}", i), 100 + i, false);
        }
        assert_eq!(s.thread_messages(uuid_a()).count(), 0, "outgoing row evicted");
        assert!(s.is_self_initiated(uuid_a()), "exemption survives");
    }

    #[test]
    fn clear_wipes_self_initiated() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "hi".into(), 100);
        s.clear();
        assert!(!s.is_self_initiated(uuid_a()));
    }

    #[test]
    fn seed_marks_outgoing_rows_self_initiated() {
        let mut s = store();
        s.seed([
            ThreadMessage {
                uuid: uuid_a(),
                author_label: "You".into(),
                body: "hi".into(),
                timestamp: 1,
                outgoing: true,
                status: SendStatus::Delivered,
                read: true,
                group: false,
            },
            ThreadMessage {
                uuid: uuid_b(),
                author_label: "Alice".into(),
                body: "yo".into(),
                timestamp: 2,
                outgoing: false,
                status: SendStatus::Sent,
                read: false,
                group: false,
            },
        ]);
        assert!(s.is_self_initiated(uuid_a()));
        assert!(!s.is_self_initiated(uuid_b()));
    }

    #[test]
    fn dialogues_sorted_newest_first_across_threads() {
        let mut s = store();
        s.push_incoming(uuid_a(), "Alice".into(), "old".into(), 100, false);
        s.push_incoming(uuid_b(), "Bob".into(), "new".into(), 900, false);
        assert_eq!(s.dialogues()[0].uuid, uuid_b());
        assert_eq!(s.dialogues()[1].uuid, uuid_a());
    }
}
