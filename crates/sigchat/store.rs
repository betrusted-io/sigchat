use std::collections::{HashMap, HashSet};

use uuid::Uuid;

use crate::dialogue::{
    DialogueSummary, SendStatus, ThreadMessage, apply_username_hints, give_name, looks_like_raw_uuid,
    rebuild_summaries,
};

const RECEIPT_TIMESTAMPS_MAX: usize = 100;

pub struct MessageStore {
    messages: Vec<ThreadMessage>,
    dialogues: Vec<DialogueSummary>,
    thread_titles: HashMap<Uuid, String>,
    peer_usernames: HashMap<Uuid, String>,
    peer_phones: HashMap<Uuid, String>,
    self_initiated: HashSet<Uuid>,
    groups: HashSet<Uuid>,
    thread_capacity: usize,
    capacity: usize,
}

impl MessageStore {
    pub fn new(thread_capacity: usize, capacity: usize) -> Self {
        Self {
            messages: Vec::with_capacity(capacity),
            dialogues: Vec::new(),
            thread_titles: HashMap::new(),
            peer_usernames: HashMap::new(),
            peer_phones: HashMap::new(),
            self_initiated: HashSet::new(),
            groups: HashSet::new(),
            thread_capacity,
            capacity,
        }
    }

    pub fn dialogues(&self) -> &[DialogueSummary] { &self.dialogues }

    pub fn thread_messages(&self, uuid: Uuid) -> impl Iterator<Item = &ThreadMessage> {
        self.messages.iter().filter(move |m| m.uuid == uuid)
    }

    pub fn total_unread(&self) -> u32 { self.dialogues.iter().map(|d| d.unread_count).sum() }

    pub fn is_group_thread(&self, uuid: Uuid) -> bool { self.groups.contains(&uuid) }

    pub fn peer_username(&self, uuid: Uuid) -> Option<&str> {
        self.peer_usernames.get(&uuid).map(|s| s.as_str())
    }

    pub fn peer_phone(&self, uuid: Uuid) -> Option<&str> { self.peer_phones.get(&uuid).map(|s| s.as_str()) }

    pub fn set_peer_phone(&mut self, uuid: Uuid, phone: &str) {
        self.peer_phones.entry(uuid).or_insert_with(|| phone.to_string());
    }

    pub fn thread_title(&self, uuid: Uuid) -> Option<&str> {
        self.thread_titles.get(&uuid).map(|s| s.as_str())
    }

    pub fn is_self_initiated(&self, uuid: Uuid) -> bool { self.self_initiated.contains(&uuid) }

    fn known_incoming_label(&self, uuid: Uuid) -> Option<String> {
        self.messages
            .iter()
            .rev()
            .find(|m| m.uuid == uuid && !m.outgoing && !looks_like_raw_uuid(&m.author_label))
            .map(|m| m.author_label.clone())
    }

    pub fn push_incoming(
        &mut self,
        uuid: Uuid,
        author_label: String,
        body: String,
        timestamp: u64,
        group: bool,
    ) {
        let author_label = if !group && looks_like_raw_uuid(&author_label) {
            self.known_incoming_label(uuid).unwrap_or(author_label)
        } else {
            author_label
        };
        self.evict_if_full(uuid);
        self.note_group(uuid, group);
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

    pub fn push_synced_outgoing(&mut self, uuid: Uuid, body: String, timestamp: u64, group: bool) {
        self.self_initiated.insert(uuid);
        self.evict_if_full(uuid);
        self.note_group(uuid, group);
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

    pub fn push_outgoing_pending(&mut self, uuid: Uuid, body: String, timestamp: u64) {
        self.self_initiated.insert(uuid);
        self.evict_if_full(uuid);
        self.messages.push(ThreadMessage {
            uuid,
            author_label: "You".to_string(),
            body,
            timestamp,
            outgoing: true,
            status: SendStatus::Pending,
            read: true,
            group: false,
        });
        self.rebuild();
    }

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

    pub fn mark_receipt(&mut self, timestamps: &[u64], sender: Uuid) -> Vec<u64> {
        let mut marked = Vec::new();
        for &ts in timestamps.iter().rev().take(RECEIPT_TIMESTAMPS_MAX) {
            if !marked.contains(&ts) && self.mark_send_delivered(ts, sender) {
                marked.push(ts);
            }
        }
        marked
    }

    fn mark_send_delivered(&mut self, timestamp: u64, sender: Uuid) -> bool {
        self.set_outgoing_status(timestamp, Some(sender), SendStatus::Delivered)
    }

    pub fn outgoing_thread(&self, timestamp: u64) -> Option<Uuid> {
        self.messages.iter().rev().find(|m| m.outgoing && m.timestamp == timestamp).map(|m| m.uuid)
    }

    pub fn mark_send_failed(&mut self, timestamp: u64) -> bool {
        self.set_outgoing_status(timestamp, None, SendStatus::Failed)
    }

    pub fn mark_send_unconfirmed(&mut self, timestamp: u64) -> bool {
        self.set_outgoing_status(timestamp, None, SendStatus::Unconfirmed)
    }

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

    pub fn resolve_author_labels(&mut self, uuid: Uuid, name: &str) -> bool {
        let mut touched = false;
        for m in self.messages.iter_mut() {
            touched |= give_name(&mut m.author_label, uuid, name);
        }
        if touched {
            self.rebuild();
        }
        touched
    }

    pub fn clear(&mut self) {
        self.messages.clear();
        self.dialogues.clear();
        self.thread_titles.clear();
        self.peer_usernames.clear();
        self.peer_phones.clear();
        self.self_initiated.clear();
        self.groups.clear();
    }

    fn note_group(&mut self, uuid: Uuid, group: bool) {
        if group {
            self.groups.insert(uuid);
        }
    }

    fn evict_if_full(&mut self, uuid: Uuid) {
        let thread_full = self.thread_messages(uuid).count() >= self.thread_capacity;
        if !thread_full && self.messages.len() < self.capacity {
            return;
        }
        let victim = self
            .messages
            .iter()
            .enumerate()
            .filter(|(_, m)| !thread_full || m.uuid == uuid)
            .min_by_key(|(_, m)| (m.status == SendStatus::Pending, !m.read))
            .map(|(i, _)| i);
        if let Some(i) = victim {
            self.messages.remove(i);
        }
    }

    fn set_outgoing_status(&mut self, timestamp: u64, peer: Option<Uuid>, status: SendStatus) -> bool {
        let matched = self.messages.iter_mut().rev().find(|m| {
            m.outgoing && m.timestamp == timestamp && (m.group || peer.is_none_or(|p| p == m.uuid))
        });
        match matched {
            Some(m) => {
                if m.status != SendStatus::Delivered {
                    m.status = status;
                    self.rebuild();
                }
                true
            }
            None => false,
        }
    }

    fn rebuild(&mut self) {
        self.dialogues = rebuild_summaries(&self.messages, &self.thread_titles);
        apply_username_hints(&mut self.dialogues, &self.peer_usernames);
    }

    pub fn set_thread_title(&mut self, uuid: Uuid, title: &str) -> bool {
        if title.is_empty() || self.thread_titles.get(&uuid).map(|t| t.as_str()) == Some(title) {
            return false;
        }
        self.thread_titles.insert(uuid, title.to_string());
        self.rebuild();
        true
    }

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

    fn store() -> MessageStore { MessageStore::new(CAP, CAP) }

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

    #[test]
    fn eviction_spares_a_row_that_is_still_sending() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "slow".into(), 1);
        for i in 0..CAP as u64 {
            s.push_incoming(uuid_b(), "Bob".into(), format!("m{}", i), 100 + i, false);
        }
        assert!(s.mark_send_failed(1), "the result of the send finds its row");
        assert_eq!(s.thread_messages(uuid_b()).count(), CAP - 1);
    }

    #[test]
    fn eviction_still_holds_the_limit_when_every_row_is_sending() {
        let mut s = store();
        for i in 0..=CAP as u64 {
            s.push_outgoing_pending(uuid_a(), format!("m{}", i), i);
        }
        let kept: Vec<_> = s.thread_messages(uuid_a()).map(|m| m.timestamp).collect();
        assert_eq!(kept, [1, 2, 3, 4, 5]);
    }

    fn bodies(s: &MessageStore, uuid: Uuid) -> Vec<&str> {
        s.thread_messages(uuid).map(|m| m.body.as_str()).collect()
    }

    #[test]
    fn a_busy_conversation_leaves_the_unread_message_of_another() {
        let mut s = MessageStore::new(CAP, 4 * CAP);
        s.push_incoming(uuid_a(), "Alice".into(), "lunch?".into(), 1, false);
        for i in 0..100 {
            s.push_incoming(uuid_b(), "Bob".into(), format!("m{}", i), 100 + i, true);
        }
        assert_eq!(bodies(&s, uuid_a()), ["lunch?"]);
        assert_eq!(bodies(&s, uuid_b()), ["m95", "m96", "m97", "m98", "m99"]);
        assert_eq!(s.total_unread(), 1 + CAP as u32);
    }

    #[test]
    fn a_full_conversation_drops_its_own_read_row_before_an_older_unread_one() {
        let mut s = MessageStore::new(3, 10);
        s.push_synced_outgoing(uuid_b(), "read elsewhere".into(), 1, false);
        s.push_incoming(uuid_a(), "Alice".into(), "unread".into(), 2, false);
        s.push_synced_outgoing(uuid_a(), "from the phone".into(), 3, false);
        s.push_incoming(uuid_a(), "Alice".into(), "second".into(), 4, false);
        s.push_incoming(uuid_a(), "Alice".into(), "third".into(), 5, false);
        assert_eq!(bodies(&s, uuid_a()), ["unread", "second", "third"]);
        assert_eq!(bodies(&s, uuid_b()), ["read elsewhere"]);
    }

    #[test]
    fn a_group_stays_a_group_when_its_last_row_is_dropped() {
        let mut s = MessageStore::new(CAP, CAP);
        s.push_incoming(uuid_a(), "Bob".into(), "party is off".into(), 1, true);
        s.mark_thread_read(uuid_a());
        for i in 0..CAP as u64 {
            s.push_incoming(uuid_b(), "Alice".into(), format!("m{}", i), 100 + i, false);
        }
        assert!(bodies(&s, uuid_a()).is_empty());
        assert!(s.is_group_thread(uuid_a()), "a reply is still refused");
        assert!(!s.is_group_thread(uuid_b()));
        s.clear();
        assert!(!s.is_group_thread(uuid_a()));
    }

    #[test]
    fn the_overall_limit_drops_read_rows_first_then_the_oldest_unread() {
        let mut s = MessageStore::new(3, 4);
        let id = |i: u128| Uuid::from_u128(i);
        s.push_incoming(id(1), "One".into(), "unread".into(), 1, false);
        s.push_incoming(id(2), "Two".into(), "read".into(), 2, false);
        s.mark_thread_read(id(2));
        s.push_outgoing_pending(id(3), "sending".into(), 3);
        s.push_incoming(id(4), "Four".into(), "four".into(), 4, false);
        s.push_incoming(id(5), "Five".into(), "five".into(), 5, false);
        assert!(bodies(&s, id(2)).is_empty(), "the read row goes first");
        assert_eq!(bodies(&s, id(1)), ["unread"]);
        s.push_incoming(id(6), "Six".into(), "six".into(), 6, false);
        assert!(bodies(&s, id(1)).is_empty(), "then the oldest unread one");
        assert_eq!(bodies(&s, id(3)), ["sending"]);
        assert_eq!(s.messages.len(), 4);
    }

    #[test]
    fn send_complete_then_delivery_receipt_walks_sending_sent_delivered() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "Ping heard, pong".into(), 500);
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Pending);
        assert!(s.mark_send_sent(500), "SendComplete finds the row");
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Sent);
        assert_eq!(s.dialogues()[0].last_msg_status, SendStatus::Sent);
        assert!(s.mark_send_delivered(500, uuid_a()), "DeliveryReceipt finds the row");
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Delivered);
        assert_eq!(s.dialogues()[0].last_msg_status, SendStatus::Delivered);
    }

    #[test]
    fn late_send_complete_cannot_demote_a_delivered_row() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert!(s.mark_send_delivered(500, uuid_a()));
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
    fn a_late_error_cannot_demote_a_delivered_row() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert!(s.mark_send_delivered(500, uuid_a()));
        assert!(s.mark_send_failed(500) && s.mark_send_unconfirmed(500), "still counts as matched");
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Delivered);
    }

    #[test]
    fn delivery_receipt_promotes_an_unconfirmed_row() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert!(s.mark_send_unconfirmed(500));
        assert_eq!(s.dialogues()[0].last_msg_status, SendStatus::Unconfirmed);
        assert!(s.mark_send_delivered(500, uuid_a()));
        assert_eq!(s.dialogues()[0].last_msg_status, SendStatus::Delivered);
    }

    #[test]
    fn delivery_receipt_promotes_a_failed_row() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert!(s.mark_send_failed(500));
        assert!(s.mark_send_delivered(500, uuid_a()));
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
        assert!(s.mark_send_delivered(500, uuid_a()));
        let msgs: Vec<_> = s.thread_messages(uuid_a()).collect();
        assert_eq!(msgs[0].status, SendStatus::Delivered);
        assert_eq!(s.dialogues()[0].last_msg_status, SendStatus::Delivered);
    }

    #[test]
    fn mark_send_delivered_returns_false_without_match() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert!(!s.mark_send_delivered(501, uuid_a()));
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Pending);
    }

    #[test]
    fn a_receipt_from_someone_else_marks_nothing() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "to A".into(), 500);
        assert!(s.mark_receipt(&[500], uuid_b()).is_empty());
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Pending);
        assert_eq!(s.mark_receipt(&[499, 500], uuid_a()), [500]);
    }

    #[test]
    fn a_receipt_finds_the_senders_row_among_equal_timestamps() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "to A".into(), 500);
        s.push_outgoing_pending(uuid_b(), "to B".into(), 500);
        assert_eq!(s.mark_receipt(&[500], uuid_a()), [500]);
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Delivered);
        assert_eq!(s.thread_messages(uuid_b()).next().unwrap().status, SendStatus::Pending);
    }

    #[test]
    fn a_group_row_is_marked_by_any_members_receipt() {
        let mut s = store();
        s.push_synced_outgoing(uuid_a(), "to the group".into(), 500, true);
        assert_eq!(s.mark_receipt(&[500], uuid_b()), [500]);
    }

    #[test]
    fn a_timestamp_listed_a_hundred_times_marks_its_row_once() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "one".into(), 500);
        assert_eq!(s.mark_receipt(&[500; 100], uuid_a()), [500]);
    }

    #[test]
    fn a_long_receipt_is_read_only_at_its_end() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "old".into(), 1);
        s.push_outgoing_pending(uuid_a(), "new".into(), 50_000);
        let listed: Vec<u64> = (1..=50_000).collect();
        assert_eq!(s.mark_receipt(&listed, uuid_a()), [50_000]);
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
        assert!(!s.mark_send_delivered(500, uuid_a()));
        assert_eq!(s.thread_messages(uuid_a()).next().unwrap().status, SendStatus::Sent);
    }

    #[test]
    fn send_status_match_picks_newest_of_duplicate_timestamps() {
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "first".into(), 500);
        s.push_outgoing_pending(uuid_a(), "second".into(), 500);
        assert!(s.mark_send_delivered(500, uuid_a()));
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

    #[test]
    fn live_append_to_the_open_thread_stays_read() {
        let mut s = store();
        s.push_incoming(uuid_a(), "Alice".into(), "hi".into(), 100, false);
        s.mark_thread_read(uuid_a());
        assert_eq!(s.total_unread(), 0);
        s.push_incoming(uuid_a(), "Alice".into(), "you there?".into(), 200, false);
        s.mark_thread_read(uuid_a());
        assert_eq!(s.total_unread(), 0, "a message live-appended into the open thread must not stay unread");
    }

    #[test]
    fn without_the_live_append_read_call_a_second_message_stays_unread() {
        let mut s = store();
        s.push_incoming(uuid_a(), "Alice".into(), "hi".into(), 100, false);
        s.mark_thread_read(uuid_a());
        s.push_incoming(uuid_a(), "Alice".into(), "you there?".into(), 200, false);
        assert_eq!(s.total_unread(), 1, "only the mark_thread_read call makes a new message read");
    }

    #[test]
    fn a_later_message_adopts_the_name_the_thread_already_resolved() {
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
    fn a_group_row_does_not_take_another_members_name() {
        let mut s = store();
        let carol = uuid_b().to_string();
        s.push_incoming(uuid_a(), "Bob".into(), "from Bob".into(), 100, true);
        s.push_incoming(uuid_a(), carol.clone(), "from Carol".into(), 200, true);
        assert_eq!(s.thread_messages(uuid_a()).nth(1).unwrap().author_label, carol);
    }

    #[test]
    fn an_unresolved_thread_keeps_the_uuid_label() {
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
        let raw = uuid_a().to_string();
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
    fn a_group_members_name_reaches_that_members_rows_only() {
        let mut s = store();
        let group = Uuid::from_u128(7);
        s.push_incoming(group, uuid_a().to_string(), "from Alice".into(), 100, true);
        s.push_incoming(group, uuid_b().to_string(), "from Bob".into(), 200, true);
        assert!(s.resolve_author_labels(uuid_a(), "Alice"));
        let labels: Vec<_> = s.thread_messages(group).map(|m| m.author_label.clone()).collect();
        assert_eq!(labels, ["Alice".to_string(), uuid_b().to_string()]);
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
    fn set_peer_username_labels_a_thread_with_no_incoming_messages_yet() {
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
        let mut s = store();
        s.push_outgoing_pending(uuid_a(), "first".into(), 1);
        s.mark_send_sent(1);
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
    fn dialogues_sorted_newest_first_across_threads() {
        let mut s = store();
        s.push_incoming(uuid_a(), "Alice".into(), "old".into(), 100, false);
        s.push_incoming(uuid_b(), "Bob".into(), "new".into(), 900, false);
        assert_eq!(s.dialogues()[0].uuid, uuid_b());
        assert_eq!(s.dialogues()[1].uuid, uuid_a());
    }
}
