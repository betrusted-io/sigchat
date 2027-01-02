use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use presage_store_pddb::{Error, KvBackend, PddbStore};
use uuid::Uuid;

use crate::dialogue::{SendStatus, ThreadMessage};

pub const DICT_REQUEST_STATE: &str = "signal.request_state";

pub const PENDING_BUFFER_CAP: usize = crate::THREAD_CAPACITY;

const PENDING_REQUESTS_MAX: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestState {
    Pending,
    Accepted,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateOutcome {
    Deliver,
    DeliverNewlyAccepted,
    GatePending,
}

pub fn gate_decision(state: Option<RequestState>, self_initiated: bool) -> GateOutcome {
    match state {
        Some(RequestState::Accepted) => GateOutcome::Deliver,
        Some(RequestState::Pending) => GateOutcome::GatePending,
        Some(RequestState::Rejected) | None => {
            if self_initiated {
                GateOutcome::DeliverNewlyAccepted
            } else {
                GateOutcome::GatePending
            }
        }
    }
}

pub fn group_thread(master_key: &[u8]) -> Uuid { Uuid::new_v5(&Uuid::NAMESPACE_OID, master_key) }

#[derive(Debug, Clone)]
pub struct PendingMsg {
    pub sender: Uuid,
    pub author_label: String,
    pub body: String,
    pub timestamp: u64,
    pub group: bool,
}

impl PendingMsg {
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

#[derive(Debug, Clone)]
pub struct PendingRequest {
    pub msgs: Vec<PendingMsg>,
    pub first_contact_ms: u64,
    pub phone: Option<String>,
    pub total_seen: u32,
    pub senders: HashSet<Uuid>,
}

impl PendingRequest {
    pub fn last_ts(&self) -> u64 { self.msgs.last().map(|m| m.timestamp).unwrap_or(self.first_contact_ms) }

    pub fn is_group(&self) -> bool { self.msgs.iter().any(|m| m.group) }
}

pub struct RequestStore {
    backend: Arc<dyn KvBackend>,
    states: HashMap<Uuid, RequestState>,
    unreadable: HashSet<Uuid>,
    pending: HashMap<Uuid, PendingRequest>,
    arrivals: VecDeque<Uuid>,
    loaded: bool,
}

impl RequestStore {
    pub fn new(backend: Arc<dyn KvBackend>) -> Self {
        Self {
            backend,
            states: HashMap::new(),
            unreadable: HashSet::new(),
            pending: HashMap::new(),
            arrivals: VecDeque::new(),
            loaded: false,
        }
    }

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
                    log::warn!(
                        "sigchat/msgreq: request_state key {:?} is not a uuid; ignored",
                        presage_store_pddb::log_id(&k)
                    );
                    continue;
                }
            };
            match self.backend.get(DICT_REQUEST_STATE, &k) {
                Ok(Some(v)) => match RequestState::from_bytes(&v) {
                    Some(RequestState::Pending) => {}
                    Some(s) => {
                        self.states.entry(uuid).or_insert(s);
                    }
                    None => {
                        self.unreadable.insert(uuid);
                        log::warn!(
                            "sigchat/msgreq: request_state value for {} unrecognized; treated as absent",
                            presage_store_pddb::log_id(&k)
                        );
                    }
                },
                Ok(None) => {}
                Err(e) => {
                    log::warn!("sigchat/msgreq: request_state read failed ({}); retrying later", e);
                    return;
                }
            }
        }
        self.loaded = true;
    }

    fn persist(&mut self, uuid: Uuid, state: RequestState) {
        self.states.insert(uuid, state);
        let key = uuid.simple().to_string();
        if let Err(e) = self.backend.put(DICT_REQUEST_STATE, &key, state.to_byte()) {
            log::warn!(
                "sigchat/msgreq: request_state persist failed for {} ({}); state is RAM-only this session",
                presage_store_pddb::log_id(&key),
                e
            );
        }
    }

    pub fn state(&mut self, uuid: Uuid) -> Option<RequestState> {
        self.ensure_loaded();
        self.states.get(&uuid).copied()
    }

    pub fn is_pending(&self, uuid: Uuid) -> bool {
        matches!(self.states.get(&uuid), Some(RequestState::Pending))
    }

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

    pub fn buffer_pending(&mut self, uuid: Uuid, mut msg: PendingMsg, phone: Option<String>) -> Option<Uuid> {
        self.ensure_loaded();
        if !msg.group && crate::dialogue::looks_like_raw_uuid(&msg.author_label) {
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
        self.states.insert(uuid, RequestState::Pending);
        if !self.pending.contains_key(&uuid) {
            self.arrivals.push_back(uuid);
        }
        let entry = self.pending.entry(uuid).or_insert_with(|| PendingRequest {
            msgs: Vec::new(),
            first_contact_ms: msg.timestamp,
            phone: None,
            total_seen: 0,
            senders: HashSet::new(),
        });
        if entry.phone.is_none() {
            entry.phone = phone;
        }
        entry.senders.insert(msg.sender);
        entry.total_seen = entry.total_seen.saturating_add(1);
        if entry.msgs.len() >= PENDING_BUFFER_CAP {
            entry.msgs.remove(0);
        }
        entry.msgs.push(msg);
        let full = self.arrivals.len() > PENDING_REQUESTS_MAX;
        let dropped = self.arrivals.front().copied().filter(|_| full);
        if let Some(oldest) = dropped {
            self.push_off(oldest);
            log::warn!("sigchat/msgreq: request list full; dropped the oldest request");
        }
        dropped
    }

    fn push_off(&mut self, uuid: Uuid) {
        let stored = self.backend.get(DICT_REQUEST_STATE, &uuid.simple().to_string());
        let may_be_accepted = stored.map_or(true, |v| {
            v.is_some_and(|v| matches!(RequestState::from_bytes(&v), None | Some(RequestState::Accepted)))
        });
        if !may_be_accepted {
            return self.reject(uuid);
        }
        self.states.remove(&uuid);
        self.arrivals.retain(|u| *u != uuid);
        self.pending.remove(&uuid);
        self.loaded = false;
    }

    pub fn accept(&mut self, uuid: Uuid) -> Vec<PendingMsg> {
        self.ensure_loaded();
        self.persist(uuid, RequestState::Accepted);
        self.arrivals.retain(|u| *u != uuid);
        self.pending.remove(&uuid).map(|p| p.msgs).unwrap_or_default()
    }

    pub fn reject(&mut self, uuid: Uuid) {
        self.ensure_loaded();
        self.states.remove(&uuid);
        self.unreadable.remove(&uuid);
        self.arrivals.retain(|u| *u != uuid);
        let senders = self.pending.remove(&uuid).map(|p| p.senders).unwrap_or_default();
        if let Err(e) = self.forget(uuid, senders) {
            log::warn!(
                "sigchat/msgreq: records of {} not all deleted ({})",
                presage_store_pddb::log_id(&uuid.to_string()),
                e
            );
        }
    }

    fn forget(&self, uuid: Uuid, senders: HashSet<Uuid>) -> Result<(), Error> {
        self.backend.delete(DICT_REQUEST_STATE, &uuid.simple().to_string())?;
        if !self.loaded {
            return Err(Error::Backend("earlier answers unknown, contacts left".into()));
        }
        let in_use = |u: &Uuid| {
            self.unreadable.contains(u) || self.states.get(u).is_some_and(|s| *s != RequestState::Rejected)
        };
        let store = PddbStore::new(self.backend.clone());
        let mut contacts = senders;
        contacts.insert(uuid);
        let mut needed: HashSet<Uuid> = self.pending.values().flat_map(|p| &p.senders).copied().collect();
        let mut own_group = None;
        for (master_key, members) in store.group_members()? {
            let thread = group_thread(&master_key);
            if thread == uuid {
                own_group = Some(master_key);
                contacts.extend(members.unwrap_or_default());
            } else if in_use(&thread) {
                let unknown = || Error::Backend("members of a group unknown, contacts left".into());
                needed.extend(members.ok_or_else(unknown)?);
            }
        }
        if let Some(master_key) = own_group {
            store.forget_group(&master_key)?;
        }
        contacts.retain(|u| !in_use(u) && !needed.contains(u));
        store.forget_contacts(&contacts)
    }

    pub fn resolve_author_labels(&mut self, uuid: Uuid, name: &str) -> bool {
        let mut touched = false;
        for m in self.pending.values_mut().flat_map(|p| &mut p.msgs) {
            touched |= crate::dialogue::give_name(&mut m.author_label, uuid, name);
        }
        touched
    }

    pub fn pending(&self, uuid: Uuid) -> Option<&PendingRequest> { self.pending.get(&uuid) }

    pub fn pending_threads(&self) -> impl Iterator<Item = (Uuid, &PendingRequest)> {
        self.pending.iter().map(|(u, p)| (*u, p))
    }

    pub fn clear(&mut self) {
        self.states.clear();
        self.unreadable.clear();
        self.pending.clear();
        self.arrivals.clear();
        self.loaded = true;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use futures_lite::future::block_on;
    use presage::libsignal_service::Profile;
    use presage::libsignal_service::groups_v2::Role;
    use presage::libsignal_service::prelude::ProfileKey;
    use presage::model::contacts::Contact;
    use presage::model::groups::{Group, Member};
    use presage::store::ContentsStore;
    use presage_store_pddb::MockBackend;

    use super::*;

    fn uuid_a() -> Uuid { Uuid::from_u128(0x0123_4567_89ab_cdef_0011_2233_4455_6677) }
    fn uuid_b() -> Uuid { Uuid::from_u128(0xf0f0_f0f0_f0f0_f0f0_f0f0_f0f0_f0f0_f0f0) }

    fn msg(body: &str, ts: u64) -> PendingMsg {
        PendingMsg {
            sender: uuid_a(),
            author_label: "Mallory".into(),
            body: body.into(),
            timestamp: ts,
            group: false,
        }
    }

    fn group_msg(sender: Uuid, ts: u64) -> PendingMsg { PendingMsg { sender, group: true, ..msg("hi", ts) } }

    fn store_over(backend: &Arc<MockBackend>) -> RequestStore { RequestStore::new(backend.clone()) }

    fn fresh() -> RequestStore { store_over(&Arc::new(MockBackend::new())) }

    #[test]
    fn resolve_author_labels_renames_uuid_shaped_labels_only() {
        let mut r = fresh();
        let raw = uuid_a().to_string();
        let mut m1 = msg("first", 100);
        m1.author_label = raw.clone();
        let m2 = msg("second", 200);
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
    fn a_group_request_does_not_lend_one_members_name_to_another() {
        let mut r = fresh();
        let mut bob = msg("from Bob", 100);
        bob.group = true;
        let mut carol = msg("from Carol", 200);
        carol.author_label = uuid_b().to_string();
        carol.group = true;
        r.buffer_pending(uuid_a(), bob, None);
        r.buffer_pending(uuid_a(), carol, None);
        assert_eq!(r.pending(uuid_a()).unwrap().msgs[1].author_label, uuid_b().to_string());
    }

    #[test]
    fn a_group_members_name_reaches_that_members_rows_in_a_request() {
        let mut r = fresh();
        for (sender, ts) in [(uuid_a(), 100), (uuid_b(), 200)] {
            let m = PendingMsg { author_label: sender.to_string(), ..group_msg(sender, ts) };
            r.buffer_pending(group_thread(&GROUP), m, None);
        }
        assert!(r.resolve_author_labels(uuid_a(), "Alice"));
        let msgs = &r.pending(group_thread(&GROUP)).unwrap().msgs;
        assert_eq!((&msgs[0].author_label, &msgs[1].author_label), (&"Alice".into(), &uuid_b().to_string()));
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
        let mut r = fresh();
        let mut m = msg("hi", 100);
        m.author_label = uuid_a().to_string();
        r.buffer_pending(uuid_a(), m, None);
        r.resolve_author_labels(uuid_a(), "Alice");
        let drained = r.accept(uuid_a());
        assert_eq!(drained[0].author_label, "Alice");
    }

    #[test]
    fn gate_accepted_delivers() {
        assert_eq!(gate_decision(Some(RequestState::Accepted), false), GateOutcome::Deliver);
        assert_eq!(gate_decision(Some(RequestState::Accepted), true), GateOutcome::Deliver);
    }

    #[test]
    fn gate_first_contact_goes_pending() {
        assert_eq!(gate_decision(None, false), GateOutcome::GatePending);
    }

    #[test]
    fn gate_self_initiated_exemption_skips_the_gate() {
        assert_eq!(gate_decision(None, true), GateOutcome::DeliverNewlyAccepted);
    }

    #[test]
    fn gate_pending_stays_pending_and_buffers() {
        assert_eq!(gate_decision(Some(RequestState::Pending), false), GateOutcome::GatePending);
        assert_eq!(gate_decision(Some(RequestState::Pending), true), GateOutcome::GatePending);
    }

    #[test]
    fn gate_rejected_sender_returning_is_a_fresh_request() {
        assert_eq!(gate_decision(Some(RequestState::Rejected), false), GateOutcome::GatePending);
    }

    #[test]
    fn gate_rejected_thread_the_user_then_initiates_is_accepted() {
        assert_eq!(gate_decision(Some(RequestState::Rejected), true), GateOutcome::DeliverNewlyAccepted);
    }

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
        let mut s = fresh();
        s.buffer_pending(uuid_a(), msg("one", 100), None);
        s.buffer_pending(uuid_a(), msg("two", 200), None);
        let drained = s.accept(uuid_a());
        assert_eq!(drained.iter().map(|m| m.timestamp).collect::<Vec<_>>(), vec![100, 200]);
        assert_eq!(s.state(uuid_a()), Some(RequestState::Accepted));
        assert!(!s.is_pending(uuid_a()));
        assert!(s.pending(uuid_a()).is_none(), "buffer drained");
        assert!(s.accept(uuid_a()).is_empty(), "second accept drains nothing");
        assert_eq!(gate_decision(s.state(uuid_a()), false), GateOutcome::Deliver);
    }

    #[test]
    fn reject_drops_the_buffer_and_the_next_message_starts_fresh() {
        let mut s = fresh();
        s.buffer_pending(uuid_a(), msg("spam", 100), None);
        s.reject(uuid_a());
        assert_eq!(s.state(uuid_a()), None);
        assert!(s.pending(uuid_a()).is_none(), "buffer dropped, overview row gone");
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
    fn a_flood_of_requests_keeps_the_newest_and_stores_none() {
        let backend = Arc::new(MockBackend::new());
        let mut s = store_over(&backend);
        s.note_exempt(uuid_a(), "test");
        for i in 0..5_000u64 {
            s.buffer_pending(Uuid::from_u128(1_000 + i as u128), msg("spam", 9_000 - i), None);
        }
        assert_eq!(s.pending_threads().count(), PENDING_REQUESTS_MAX);
        assert_eq!(s.states.len(), PENDING_REQUESTS_MAX + 1);
        assert_eq!(s.arrivals.len(), PENDING_REQUESTS_MAX);
        assert!(s.is_pending(Uuid::from_u128(5_999)), "the last to arrive is kept");
        assert!(!s.is_pending(Uuid::from_u128(1_000)), "the first to arrive is gone");
        assert_eq!(s.state(uuid_a()), Some(RequestState::Accepted));
        assert_eq!(backend.list_keys(DICT_REQUEST_STATE).unwrap(), vec![uuid_a().simple().to_string()]);
    }

    #[test]
    fn an_answered_request_makes_room_and_a_full_list_names_what_it_drops() {
        let mut s = fresh();
        let id = |i: usize| Uuid::from_u128(i as u128 + 1);
        for i in 0..PENDING_REQUESTS_MAX {
            assert_eq!(s.buffer_pending(id(i), msg("hi", 1), None), None);
        }
        assert_eq!(s.buffer_pending(id(0), msg("again", 2), None), None, "a known request needs no room");
        s.accept(id(0));
        s.reject(id(1));
        assert_eq!(s.buffer_pending(id(100), msg("hi", 3), None), None);
        assert_eq!(s.buffer_pending(id(101), msg("hi", 4), None), None);
        assert_eq!(s.buffer_pending(id(102), msg("hi", 5), None), Some(id(2)));
        assert_eq!(s.state(id(0)), Some(RequestState::Accepted));
        assert_eq!(s.state(id(1)), None);
        assert_eq!(s.state(id(2)), None);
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

    #[test]
    fn states_round_trip_across_reinstantiation() {
        let backend = Arc::new(MockBackend::new());
        let mut a = store_over(&backend);
        a.buffer_pending(uuid_a(), msg("hi", 100), None);
        a.accept(uuid_a());
        a.buffer_pending(uuid_b(), msg("spam", 200), None);
        let mut b = store_over(&backend);
        assert_eq!(b.state(uuid_a()), Some(RequestState::Accepted));
        assert_eq!(b.state(uuid_b()), None, "an unanswered request is kept in memory only");
        assert_eq!(gate_decision(b.state(uuid_a()), false), GateOutcome::Deliver);
        assert_eq!(gate_decision(b.state(uuid_b()), false), GateOutcome::GatePending);
    }

    #[test]
    fn a_rejected_mark_of_an_older_build_is_read_and_goes_with_the_next_delete() {
        let backend = Arc::new(MockBackend::new());
        backend.put(DICT_REQUEST_STATE, &uuid_a().simple().to_string(), b"R").unwrap();
        let mut s = store_over(&backend);
        assert_eq!(s.state(uuid_a()), Some(RequestState::Rejected));
        s.buffer_pending(uuid_a(), msg("x", 1), None);
        s.reject(uuid_a());
        assert_eq!(contents(&backend), contents(&MockBackend::new()));
    }

    const GROUP: [u8; 32] = [7; 32];

    fn contents(backend: &MockBackend) -> String { format!("{:?}", backend) }

    fn save_contact(backend: &Arc<MockBackend>, uuid: Uuid, profile_key: Vec<u8>) {
        let contact = Contact {
            uuid,
            phone_number: None,
            name: "Mallory".into(),
            verified: Default::default(),
            profile_key,
            expire_timer: 0,
            expire_timer_version: 1,
            inbox_position: 0,
            avatar: None,
        };
        block_on(PddbStore::new(backend.clone()).save_contact(&contact)).unwrap();
    }

    fn save_sender(backend: &Arc<MockBackend>, uuid: Uuid) {
        let key = ProfileKey::create([1; 32]);
        let mut store = PddbStore::new(backend.clone());
        save_contact(backend, uuid, key.get_bytes().to_vec());
        block_on(async {
            store.upsert_profile_key(&uuid, key).await.unwrap();
            store.save_profile(uuid, key, Profile::default()).await.unwrap();
            store.save_profile_avatar(uuid, key, &vec![1]).await.unwrap();
        });
    }

    fn save_group(backend: &Arc<MockBackend>, members: &[Uuid]) {
        let member = |u: &Uuid| Member {
            aci: (*u).into(),
            role: Role::Default,
            profile_key: ProfileKey::create([1; 32]),
            joined_at_revision: 0,
        };
        let group = Group {
            title: "party".into(),
            avatar: String::new(),
            disappearing_messages_timer: None,
            access_control: None,
            revision: 1,
            members: members.iter().map(member).collect(),
            pending_members: vec![],
            requesting_members: vec![],
            invite_link_password: vec![],
            description: None,
        };
        let store = PddbStore::new(backend.clone());
        block_on(async {
            store.save_group(GROUP, group).await.unwrap();
            store.save_group_avatar(GROUP, &vec![1]).await.unwrap();
        });
    }

    #[test]
    fn a_deleted_request_leaves_nothing_in_the_store() {
        let backend = Arc::new(MockBackend::new());
        let mut s = store_over(&backend);
        s.buffer_pending(uuid_a(), msg("spam", 1), None);
        save_sender(&backend, uuid_a());
        s.reject(uuid_a());
        assert_eq!(contents(&backend), contents(&MockBackend::new()));
    }

    #[test]
    fn a_request_pushed_off_the_list_takes_its_records_along() {
        let backend = Arc::new(MockBackend::new());
        let mut s = store_over(&backend);
        save_sender(&backend, uuid_a());
        let mut push = |request: Uuid, sender: Uuid| {
            s.buffer_pending(request, PendingMsg { sender, ..msg("spam", 1) }, None);
        };
        push(uuid_a(), uuid_a());
        for request in (1..PENDING_REQUESTS_MAX as u128).map(Uuid::from_u128) {
            push(request, request);
        }
        push(group_thread(&GROUP), uuid_a());
        assert_eq!(backend.list_keys("signal.contacts").unwrap().len(), 1, "wrote in the newest request");
        for request in (100..100 + PENDING_REQUESTS_MAX as u128).map(Uuid::from_u128) {
            push(request, request);
        }
        assert_eq!(contents(&backend), contents(&MockBackend::new()));
    }

    #[derive(Debug, Default)]
    struct Faulty {
        records: Arc<MockBackend>,
        listed: AtomicBool,
        damaged: &'static str,
    }

    impl KvBackend for Faulty {
        fn get(&self, dict: &str, key: &str) -> Result<Option<Vec<u8>>, Error> {
            if dict == self.damaged {
                return Err(Error::Unreadable("damaged page".into()));
            }
            self.records.get(dict, key)
        }

        fn put(&self, dict: &str, key: &str, value: &[u8]) -> Result<(), Error> {
            self.records.put(dict, key, value)
        }

        fn delete(&self, dict: &str, key: &str) -> Result<(), Error> { self.records.delete(dict, key) }

        fn delete_dict(&self, dict: &str) -> Result<(), Error> { self.records.delete_dict(dict) }

        fn list_keys(&self, dict: &str) -> Result<Vec<String>, Error> {
            if dict == DICT_REQUEST_STATE && !self.listed.swap(true, Ordering::Relaxed) {
                return Err(Error::Backend("refused".into()));
            }
            let mut keys = self.records.list_keys(dict)?;
            keys.sort();
            Ok(keys)
        }
    }

    #[test]
    fn an_accepted_person_pushed_off_the_list_stays_accepted() {
        let backend = Arc::new(MockBackend::new());
        save_sender(&backend, uuid_a());
        store_over(&backend).note_exempt(uuid_a(), "test");
        let before = contents(&backend);
        let faulty = Faulty { records: backend.clone(), ..Default::default() };
        let mut s = RequestStore::new(Arc::new(faulty));
        s.buffer_pending(uuid_a(), msg("hi", 1), None);
        assert!(s.is_pending(uuid_a()), "the answers could not be read");
        for request in (1..=PENDING_REQUESTS_MAX as u128).map(Uuid::from_u128) {
            s.buffer_pending(request, PendingMsg { sender: request, ..msg("spam", 2) }, None);
        }
        assert_eq!(contents(&backend), before, "nothing is deleted");
        assert_eq!(s.state(uuid_a()), Some(RequestState::Accepted));
    }

    fn with_damaged(backend: &Arc<MockBackend>, damaged: &'static str) -> RequestStore {
        let listed = AtomicBool::new(true);
        RequestStore::new(Arc::new(Faulty { records: backend.clone(), listed, damaged }))
    }

    fn zero(backend: &MockBackend, dict: &str) {
        let key = backend.list_keys(dict).unwrap().remove(0);
        let len = backend.get(dict, &key).unwrap().unwrap().len();
        backend.put(dict, &key, &vec![0; len]).unwrap();
    }

    fn write_and_be_pushed_off(s: &mut RequestStore, thread: Uuid, sender: Uuid) {
        s.buffer_pending(thread, PendingMsg { sender, ..msg("hi", 1) }, None);
        for request in (1..=PENDING_REQUESTS_MAX as u128).map(Uuid::from_u128) {
            s.buffer_pending(request, PendingMsg { sender: request, ..msg("spam", 2) }, None);
        }
        assert!(!s.is_pending(thread), "pushed off the list");
    }

    fn counts(backend: &MockBackend) -> [usize; 5] {
        ["contacts", "profile_keys", "profiles", "groups", "request_state"]
            .map(|dict| backend.list_keys(&format!("signal.{dict}")).unwrap().len())
    }

    #[test]
    fn a_damaged_group_in_use_puts_off_the_delete_of_a_request() {
        let backend = Arc::new(MockBackend::new());
        save_sender(&backend, uuid_a());
        save_sender(&backend, uuid_b());
        save_group(&backend, &[uuid_a()]);
        store_over(&backend).note_exempt(group_thread(&GROUP), "test");

        write_and_be_pushed_off(&mut with_damaged(&backend, "signal.groups"), uuid_a(), uuid_a());
        assert_eq!(counts(&backend), [2, 2, 2, 1, 1], "a damaged page");

        zero(&backend, "signal.groups");
        let mut s = store_over(&backend);
        write_and_be_pushed_off(&mut s, uuid_a(), uuid_a());
        write_and_be_pushed_off(&mut s, uuid_b(), uuid_b());
        write_and_be_pushed_off(&mut s, group_thread(&[8; 32]), uuid_a());
        assert_eq!(counts(&backend), [2, 2, 2, 1, 1], "zeros");

        save_group(&backend, &[uuid_a()]);
        write_and_be_pushed_off(&mut s, uuid_a(), uuid_a());
        write_and_be_pushed_off(&mut s, uuid_b(), uuid_b());
        assert_eq!(counts(&backend), [1, 1, 1, 1, 1], "the group can be read again");
        assert_eq!(backend.list_keys("signal.contacts").unwrap(), [uuid_a().to_string()]);
    }

    #[test]
    fn a_damaged_group_that_is_not_in_use_puts_off_no_delete() {
        let backend = Arc::new(MockBackend::new());
        save_sender(&backend, uuid_a());
        save_group(&backend, &[uuid_a()]);
        zero(&backend, "signal.groups");
        let mut s = store_over(&backend);
        write_and_be_pushed_off(&mut s, uuid_a(), uuid_a());
        assert_eq!(counts(&backend), [0, 0, 0, 1, 0]);

        save_sender(&backend, uuid_a());
        write_and_be_pushed_off(&mut s, group_thread(&GROUP), uuid_a());
        assert_eq!(counts(&backend), [0; 5], "its own request");
    }

    #[test]
    fn a_delete_that_is_put_off_keeps_the_record_of_its_own_group() {
        let backend = Arc::new(MockBackend::new());
        save_sender(&backend, uuid_a());
        save_group(&backend, &[uuid_a()]);
        backend.put("signal.groups", &"08".repeat(32), &[0; 9]).unwrap();
        store_over(&backend).note_exempt(group_thread(&[8; 32]), "test");
        write_and_be_pushed_off(&mut with_damaged(&backend, ""), group_thread(&GROUP), uuid_a());
        assert_eq!(counts(&backend), [1, 1, 1, 2, 1]);
    }

    #[test]
    fn a_damaged_answer_puts_off_the_delete_of_that_person_only() {
        let backend = Arc::new(MockBackend::new());
        save_sender(&backend, uuid_a());
        store_over(&backend).note_exempt(uuid_a(), "test");

        write_and_be_pushed_off(&mut with_damaged(&backend, DICT_REQUEST_STATE), uuid_a(), uuid_a());
        assert_eq!(counts(&backend), [1, 1, 1, 0, 1], "a damaged page");

        zero(&backend, DICT_REQUEST_STATE);
        let mut s = store_over(&backend);
        write_and_be_pushed_off(&mut s, uuid_a(), uuid_a());
        assert_eq!(counts(&backend), [1, 1, 1, 0, 1], "zeros");
        write_and_be_pushed_off(&mut s, group_thread(&GROUP), uuid_a());
        assert_eq!(counts(&backend), [1, 1, 1, 0, 1], "wrote in a group");

        save_sender(&backend, uuid_b());
        write_and_be_pushed_off(&mut s, uuid_b(), uuid_b());
        assert_eq!(backend.list_keys("signal.contacts").unwrap(), [uuid_a().to_string()]);

        s.buffer_pending(uuid_a(), msg("hi", 3), None);
        s.reject(uuid_a());
        assert_eq!(counts(&backend), [0; 5], "deleted by hand");
    }

    #[test]
    fn a_damaged_answer_of_a_group_puts_off_the_delete_of_its_members() {
        let backend = Arc::new(MockBackend::new());
        save_sender(&backend, uuid_a());
        save_group(&backend, &[uuid_a()]);
        store_over(&backend).note_exempt(group_thread(&GROUP), "test");
        zero(&backend, DICT_REQUEST_STATE);
        write_and_be_pushed_off(&mut store_over(&backend), uuid_a(), uuid_a());
        assert_eq!(counts(&backend), [1, 1, 1, 1, 1]);
    }

    #[test]
    fn a_deleted_request_takes_the_profile_under_an_older_key_along() {
        let backend = Arc::new(MockBackend::new());
        let mut s = store_over(&backend);
        s.buffer_pending(uuid_a(), msg("spam", 1), None);
        save_sender(&backend, uuid_a());
        let mut store = PddbStore::new(backend.clone());
        let profiles = || backend.list_keys("signal.profiles").unwrap().len();
        block_on(store.upsert_profile_key(&uuid_a(), ProfileKey::create([1; 32]))).unwrap();
        assert_eq!(profiles(), 1, "the same key again");
        block_on(store.upsert_profile_key(&uuid_a(), ProfileKey::create([2; 32]))).unwrap();
        assert_eq!(profiles(), 0);
        s.reject(uuid_a());
        assert_eq!(contents(&backend), contents(&MockBackend::new()));
    }

    #[test]
    fn a_deleted_group_request_leaves_nothing_in_the_store() {
        let backend = Arc::new(MockBackend::new());
        let mut s = store_over(&backend);
        s.buffer_pending(group_thread(&GROUP), msg("party?", 1), None);
        save_sender(&backend, uuid_a());
        save_sender(&backend, uuid_b());
        save_group(&backend, &[uuid_a(), uuid_b()]);
        s.reject(group_thread(&GROUP));
        assert_eq!(contents(&backend), contents(&MockBackend::new()));
    }

    #[test]
    fn a_delete_spares_what_an_accepted_conversation_or_group_needs() {
        let backend = Arc::new(MockBackend::new());
        let count = |dict| backend.list_keys(dict).unwrap().len();
        let mut s = store_over(&backend);
        save_sender(&backend, uuid_a());
        save_sender(&backend, uuid_b());
        save_group(&backend, &[uuid_a(), uuid_b()]);

        s.note_exempt(group_thread(&GROUP), "test");
        s.buffer_pending(uuid_a(), msg("hi", 1), None);
        s.reject(uuid_a());
        assert_eq!((count("signal.contacts"), count("signal.profiles")), (2, 2), "a member of the group");

        backend.delete_dict(DICT_REQUEST_STATE).unwrap();
        let mut s = store_over(&backend);
        s.note_exempt(uuid_b(), "test");
        s.buffer_pending(group_thread(&GROUP), msg("hi", 2), None);
        s.reject(group_thread(&GROUP));
        assert_eq!(backend.list_keys("signal.contacts").unwrap(), [uuid_b().to_string()]);
        assert_eq!(
            (count("signal.profile_keys"), count("signal.profiles"), count("signal.groups")),
            (1, 1, 0)
        );
    }

    #[test]
    fn a_delete_spares_what_another_open_request_needs() {
        let backend = Arc::new(MockBackend::new());
        let count = |dict| backend.list_keys(dict).unwrap().len();
        let kept = |dict| (count("signal.contacts"), count("signal.profile_keys"), count(dict));
        let mut s = store_over(&backend);
        save_sender(&backend, uuid_a());
        save_sender(&backend, uuid_b());
        save_group(&backend, &[uuid_a(), uuid_b()]);
        s.buffer_pending(uuid_a(), msg("hi", 1), None);
        s.buffer_pending(group_thread(&GROUP), group_msg(uuid_b(), 2), None);
        s.reject(group_thread(&GROUP));
        assert_eq!(kept("signal.groups"), (1, 1, 0));
        assert_eq!(backend.list_keys("signal.contacts").unwrap(), [uuid_a().to_string()]);

        s.buffer_pending(group_thread(&GROUP), group_msg(uuid_a(), 3), None);
        s.reject(uuid_a());
        assert_eq!(kept("signal.profiles"), (1, 1, 1), "wrote in the open group request");

        s.reject(group_thread(&GROUP));
        save_sender(&backend, uuid_a());
        save_group(&backend, &[uuid_a(), uuid_b()]);
        s.buffer_pending(group_thread(&GROUP), group_msg(uuid_b(), 4), None);
        s.buffer_pending(uuid_a(), msg("hi", 5), None);
        s.reject(uuid_a());
        assert_eq!(kept("signal.profiles"), (1, 1, 1), "a member of the open group request");
        s.reject(group_thread(&GROUP));
        assert_eq!(contents(&backend), contents(&MockBackend::new()));
    }

    #[test]
    fn a_deleted_group_request_without_a_group_record_takes_its_senders() {
        let backend = Arc::new(MockBackend::new());
        let mut s = store_over(&backend);
        save_sender(&backend, uuid_a());
        save_sender(&backend, uuid_b());
        s.buffer_pending(group_thread(&GROUP), group_msg(uuid_b(), 0), None);
        for ts in 1..=PENDING_BUFFER_CAP as u64 {
            s.buffer_pending(group_thread(&GROUP), group_msg(uuid_a(), ts), None);
        }
        s.reject(group_thread(&GROUP));
        assert_eq!(contents(&backend), contents(&MockBackend::new()));
    }

    #[test]
    fn a_contact_from_the_phones_list_outlives_a_deleted_request() {
        let backend = Arc::new(MockBackend::new());
        let mut s = store_over(&backend);
        save_contact(&backend, uuid_a(), vec![]);
        let phone_only = contents(&backend);
        save_sender(&backend, uuid_a());
        s.buffer_pending(uuid_a(), msg("hi", 1), None);
        s.reject(uuid_a());
        assert_eq!(contents(&backend), phone_only);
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
    fn a_pending_state_stored_by_an_older_build_is_ignored() {
        let backend = Arc::new(MockBackend::new());
        backend.put(DICT_REQUEST_STATE, &uuid_a().simple().to_string(), b"P").unwrap();
        let mut s = store_over(&backend);
        assert_eq!(s.state(uuid_a()), None);
        assert!(s.note_exempt(uuid_a(), "test"));
    }

    #[test]
    fn clear_forgets_the_answers_in_memory_and_deletes_nothing() {
        let backend = Arc::new(MockBackend::new());
        let mut a = store_over(&backend);
        a.buffer_pending(uuid_a(), msg("hi", 1), None);
        a.accept(uuid_b());
        a.clear();
        assert_eq!(a.state(uuid_a()), None);
        assert!(a.pending(uuid_a()).is_none());
        assert_eq!(a.state(uuid_b()), None);
        assert_eq!(store_over(&backend).state(uuid_b()), Some(RequestState::Accepted));
    }

    #[test]
    fn clear_forgets_whose_answer_was_damaged() {
        let backend = Arc::new(MockBackend::new());
        store_over(&backend).note_exempt(uuid_a(), "test");
        zero(&backend, DICT_REQUEST_STATE);
        let mut s = store_over(&backend);
        assert_eq!(s.state(uuid_a()), None);
        s.clear();
        backend.delete_dict(DICT_REQUEST_STATE).unwrap();
        save_sender(&backend, uuid_a());
        write_and_be_pushed_off(&mut s, group_thread(&GROUP), uuid_a());
        assert_eq!(counts(&backend), [0; 5]);
    }
}
