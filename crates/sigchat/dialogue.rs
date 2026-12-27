use std::collections::HashMap;

use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendStatus {
    Pending,
    Sent,
    Delivered,
    Failed,
}

#[derive(Debug, Clone)]
pub struct ThreadMessage {
    pub uuid: Uuid,
    pub author_label: String,
    pub body: String,
    pub timestamp: u64,
    pub outgoing: bool,
    pub status: SendStatus,
    pub read: bool,
    pub group: bool,
}

#[derive(Debug, Clone)]
pub struct DialogueSummary {
    pub uuid: Uuid,
    pub display_name: String,
    pub last_msg_snippet: String,
    pub last_msg_ts: u64,
    pub last_msg_outgoing: bool,
    pub last_msg_status: SendStatus,
    pub unread_count: u32,
    pub is_group: bool,
}

pub fn rebuild_summaries(
    messages: &[ThreadMessage],
    thread_titles: &HashMap<Uuid, String>,
) -> Vec<DialogueSummary> {
    let mut by_uuid: HashMap<Uuid, DialogueSummary> = HashMap::new();
    for m in messages {
        let entry = by_uuid.entry(m.uuid).or_insert_with(|| DialogueSummary {
            uuid: m.uuid,
            display_name: short_uuid_label(&m.uuid),
            last_msg_snippet: String::new(),
            last_msg_ts: 0,
            last_msg_outgoing: false,
            last_msg_status: SendStatus::Sent,
            unread_count: 0,
            is_group: false,
        });

        entry.is_group |= m.group;

        if !m.outgoing {
            entry.display_name = if looks_like_raw_uuid(&m.author_label) {
                short_uuid_label(&m.uuid)
            } else {
                m.author_label.clone()
            };
        }

        if m.timestamp >= entry.last_msg_ts {
            entry.last_msg_ts = m.timestamp;
            entry.last_msg_snippet = ellipsize(&m.body, 32);
            entry.last_msg_outgoing = m.outgoing;
            entry.last_msg_status = m.status;
        }

        if !m.outgoing && m.status == SendStatus::Sent && !m.read {
            entry.unread_count = entry.unread_count.saturating_add(1);
        }
    }

    for (uuid, title) in thread_titles {
        if let Some(entry) = by_uuid.get_mut(uuid) {
            entry.display_name = title.clone();
        }
    }

    let mut v: Vec<DialogueSummary> = by_uuid.into_values().collect();
    v.sort_by_key(|d| std::cmp::Reverse(d.last_msg_ts));
    v
}

pub fn apply_username_hints(summaries: &mut [DialogueSummary], peer_usernames: &HashMap<Uuid, String>) {
    for s in summaries.iter_mut() {
        if s.display_name.starts_with("uuid:") {
            if let Some(name) = peer_usernames.get(&s.uuid) {
                s.display_name = name.clone();
            }
        }
    }
}

pub fn ellipsize(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max - 1).collect();
        out.push('…');
        out
    }
}

pub fn brief_relative(ts_ms: u64, now_ms: u64) -> String {
    let dt_s = now_ms.saturating_sub(ts_ms) / 1_000;
    if dt_s < 60 {
        format!("{}s", dt_s)
    } else if dt_s < 60 * 60 {
        format!("{}m", dt_s / 60)
    } else if dt_s < 24 * 60 * 60 {
        format!("{}h", dt_s / 3_600)
    } else if dt_s < 48 * 60 * 60 {
        "Yest".to_string()
    } else {
        format!("{}d", dt_s / (24 * 60 * 60))
    }
}

fn short_uuid_label(uuid: &Uuid) -> String {
    let s = uuid.simple().to_string();
    let prefix: String = s.chars().take(8).collect();
    format!("uuid:{}", prefix)
}

pub(crate) fn short_uuid_label_from_raw(label: &str) -> String {
    let prefix: String = label.chars().filter(|c| c.is_ascii_hexdigit()).take(8).collect();
    format!("uuid:{}", prefix)
}

pub(crate) fn give_name(label: &mut String, of: Uuid, name: &str) -> bool {
    let unnamed = Uuid::parse_str(label) == Ok(of) && !looks_like_raw_uuid(name);
    if unnamed {
        *label = name.to_string();
    }
    unnamed
}

pub(crate) fn looks_like_raw_uuid(s: &str) -> bool {
    let len = s.len();
    if len == 36 {
        s.chars()
            .enumerate()
            .all(|(i, c)| matches!(i, 8 | 13 | 18 | 23) == (c == '-') && (c == '-' || c.is_ascii_hexdigit()))
    } else if len == 32 {
        s.chars().all(|c| c.is_ascii_hexdigit())
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uuid_a() -> Uuid { Uuid::from_u128(0x0123_4567_89ab_cdef_0011_2233_4455_6677) }
    fn uuid_b() -> Uuid { Uuid::from_u128(0xf0f0_f0f0_f0f0_f0f0_f0f0_f0f0_f0f0_f0f0) }

    fn incoming(uuid: Uuid, ts: u64, body: &str, label: &str) -> ThreadMessage {
        ThreadMessage {
            uuid,
            author_label: label.to_string(),
            body: body.to_string(),
            timestamp: ts,
            outgoing: false,
            status: SendStatus::Sent,
            read: false,
            group: false,
        }
    }

    fn outgoing(uuid: Uuid, ts: u64, body: &str, status: SendStatus) -> ThreadMessage {
        ThreadMessage {
            uuid,
            author_label: "You".to_string(),
            body: body.to_string(),
            timestamp: ts,
            outgoing: true,
            status,
            read: true,
            group: false,
        }
    }

    #[test]
    fn ellipsize_short_unchanged() {
        assert_eq!(ellipsize("hi", 5), "hi");
    }

    #[test]
    fn ellipsize_at_boundary_unchanged() {
        assert_eq!(ellipsize("hello", 5), "hello");
    }

    #[test]
    fn ellipsize_truncates_with_ellipsis() {
        let out = ellipsize("hello world", 5);
        assert_eq!(out.chars().count(), 5);
        assert!(out.ends_with('…'));
        assert_eq!(out, "hell…");
    }

    #[test]
    fn ellipsize_zero_max_yields_empty() {
        assert_eq!(ellipsize("anything", 0), "");
    }

    #[test]
    fn ellipsize_handles_multibyte() {
        assert_eq!(ellipsize("hï", 2), "hï");
        assert_eq!(ellipsize("hïllo", 3), "hï…");
    }

    #[test]
    fn brief_relative_seconds() {
        assert_eq!(brief_relative(0, 30_000), "30s");
        assert_eq!(brief_relative(0, 59_999), "59s");
    }

    #[test]
    fn brief_relative_minutes() {
        assert_eq!(brief_relative(0, 60_000), "1m");
        assert_eq!(brief_relative(0, 12 * 60_000), "12m");
        assert_eq!(brief_relative(0, 59 * 60_000 + 999), "59m");
    }

    #[test]
    fn brief_relative_hours() {
        assert_eq!(brief_relative(0, 60 * 60_000), "1h");
        assert_eq!(brief_relative(0, 23 * 60 * 60_000), "23h");
    }

    #[test]
    fn brief_relative_yesterday() {
        assert_eq!(brief_relative(0, 24 * 60 * 60_000), "Yest");
        assert_eq!(brief_relative(0, 47 * 60 * 60_000), "Yest");
    }

    #[test]
    fn brief_relative_days() {
        assert_eq!(brief_relative(0, 48 * 60 * 60_000), "2d");
        assert_eq!(brief_relative(0, 7 * 24 * 60 * 60_000), "7d");
    }

    #[test]
    fn brief_relative_clock_skew_clamps_to_zero() {
        assert_eq!(brief_relative(1_000_000, 0), "0s");
    }

    #[test]
    fn rebuild_empty_input_yields_empty() {
        assert!(rebuild_summaries(&[], &HashMap::new()).is_empty());
    }

    #[test]
    fn rebuild_single_incoming() {
        let msgs = vec![incoming(uuid_a(), 100, "hello", "Alice")];
        let v = rebuild_summaries(&msgs, &HashMap::new());
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].uuid, uuid_a());
        assert_eq!(v[0].display_name, "Alice");
        assert_eq!(v[0].last_msg_snippet, "hello");
        assert_eq!(v[0].last_msg_ts, 100);
        assert!(!v[0].last_msg_outgoing);
        assert_eq!(v[0].unread_count, 1);
    }

    #[test]
    fn rebuild_groups_by_uuid_takes_latest() {
        let msgs = vec![
            incoming(uuid_a(), 100, "first", "Alice"),
            incoming(uuid_a(), 200, "second", "Alice"),
            incoming(uuid_a(), 50, "earlier", "Alice"),
        ];
        let v = rebuild_summaries(&msgs, &HashMap::new());
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].last_msg_ts, 200);
        assert_eq!(v[0].last_msg_snippet, "second");
        assert_eq!(v[0].unread_count, 3);
    }

    #[test]
    fn rebuild_outgoing_does_not_count_unread() {
        let msgs = vec![
            outgoing(uuid_a(), 100, "ping", SendStatus::Delivered),
            outgoing(uuid_a(), 200, "still ping", SendStatus::Pending),
        ];
        let v = rebuild_summaries(&msgs, &HashMap::new());
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].unread_count, 0);
        assert!(v[0].last_msg_outgoing);
        assert_eq!(v[0].last_msg_status, SendStatus::Pending);
        assert_eq!(v[0].last_msg_ts, 200);
    }

    #[test]
    fn rebuild_mixed_outgoing_uses_incoming_label_for_display_name() {
        let msgs = vec![
            outgoing(uuid_a(), 50, "hi there", SendStatus::Delivered),
            incoming(uuid_a(), 100, "hello", "Alice"),
        ];
        let v = rebuild_summaries(&msgs, &HashMap::new());
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].display_name, "Alice");
    }

    #[test]
    fn rebuild_outgoing_only_uses_uuid_fallback_display_name() {
        let msgs = vec![outgoing(uuid_a(), 50, "anyone there?", SendStatus::Sent)];
        let v = rebuild_summaries(&msgs, &HashMap::new());
        assert_eq!(v.len(), 1);
        assert!(v[0].display_name.starts_with("uuid:"));
    }

    #[test]
    fn rebuild_multi_uuid_sorts_by_ts_desc() {
        let msgs = vec![
            incoming(uuid_a(), 100, "older", "Alice"),
            incoming(uuid_b(), 300, "newest", "Bob"),
            incoming(uuid_a(), 200, "middle", "Alice"),
        ];
        let v = rebuild_summaries(&msgs, &HashMap::new());
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].uuid, uuid_b());
        assert_eq!(v[1].uuid, uuid_a());
        assert_eq!(v[0].last_msg_ts, 300);
        assert_eq!(v[1].last_msg_ts, 200);
    }

    #[test]
    fn rebuild_long_body_is_ellipsized_in_snippet() {
        let body = "a".repeat(80);
        let msgs = vec![incoming(uuid_a(), 100, &body, "Alice")];
        let v = rebuild_summaries(&msgs, &HashMap::new());
        assert!(v[0].last_msg_snippet.chars().count() <= 32);
        assert!(v[0].last_msg_snippet.ends_with('…'));
    }

    #[test]
    fn rebuild_unread_excludes_read_messages() {
        let mut msgs = vec![
            incoming(uuid_a(), 100, "first", "Alice"),
            incoming(uuid_a(), 200, "second", "Alice"),
            incoming(uuid_a(), 300, "third", "Alice"),
        ];
        msgs[0].read = true;
        msgs[1].read = true;
        let v = rebuild_summaries(&msgs, &HashMap::new());
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].unread_count, 1);
    }

    #[test]
    fn rebuild_all_read_yields_zero_unread() {
        let mut msgs = vec![incoming(uuid_a(), 100, "hi", "Alice"), incoming(uuid_b(), 200, "hello", "Bob")];
        for m in &mut msgs {
            m.read = true;
        }
        let v = rebuild_summaries(&msgs, &HashMap::new());
        assert_eq!(v.len(), 2);
        assert!(v.iter().all(|d| d.unread_count == 0));
    }

    #[test]
    fn rebuild_group_tag_propagates_to_summary() {
        let mut m = incoming(uuid_a(), 100, "party is off", "Bob");
        m.group = true;
        let v = rebuild_summaries(&[m], &HashMap::new());
        assert!(v[0].is_group);
    }

    #[test]
    fn rebuild_plain_thread_is_not_group() {
        let msgs = vec![incoming(uuid_a(), 100, "hello", "Alice")];
        assert!(!rebuild_summaries(&msgs, &HashMap::new())[0].is_group);
    }

    #[test]
    fn thread_title_overrides_author_label() {
        let m = ThreadMessage {
            uuid: Uuid::from_u128(7),
            author_label: "Bob".to_string(),
            body: "the party is off".to_string(),
            timestamp: 1,
            outgoing: false,
            status: SendStatus::Sent,
            read: false,
            group: true,
        };
        let mut titles = HashMap::new();
        titles.insert(Uuid::from_u128(7), "Party Planning".to_string());
        let v = rebuild_summaries(&[m], &titles);
        assert_eq!(v[0].display_name, "Party Planning");
    }

    #[test]
    fn rebuild_group_tag_is_sticky_across_messages() {
        let mut first = incoming(uuid_a(), 100, "one", "Bob");
        first.group = true;
        let second = incoming(uuid_a(), 200, "two", "Bob");
        let v = rebuild_summaries(&[first, second], &HashMap::new());
        assert_eq!(v.len(), 1);
        assert!(v[0].is_group);
    }

    #[test]
    fn apply_username_hints_fills_uuid_fallback() {
        let msgs = vec![outgoing(uuid_a(), 50, "hi there", SendStatus::Delivered)];
        let mut v = rebuild_summaries(&msgs, &HashMap::new());
        assert!(v[0].display_name.starts_with("uuid:"));
        let mut hints = HashMap::new();
        hints.insert(uuid_a(), "swordfish99".to_string());
        apply_username_hints(&mut v, &hints);
        assert_eq!(v[0].display_name, "swordfish99");
    }

    #[test]
    fn apply_username_hints_does_not_override_resolved_name() {
        let msgs = vec![incoming(uuid_a(), 100, "hello", "Alice")];
        let mut v = rebuild_summaries(&msgs, &HashMap::new());
        let mut hints = HashMap::new();
        hints.insert(uuid_a(), "swordfish99".to_string());
        apply_username_hints(&mut v, &hints);
        assert_eq!(v[0].display_name, "Alice", "a resolved contact name outranks a typed username");
    }

    #[test]
    fn apply_username_hints_does_not_override_thread_title() {
        let mut m = incoming(uuid_a(), 100, "party is off", "Bob");
        m.group = true;
        let mut titles = HashMap::new();
        titles.insert(uuid_a(), "Party Planning".to_string());
        let mut v = rebuild_summaries(&[m], &titles);
        let mut hints = HashMap::new();
        hints.insert(uuid_a(), "swordfish99".to_string());
        apply_username_hints(&mut v, &hints);
        assert_eq!(v[0].display_name, "Party Planning");
    }

    #[test]
    fn apply_username_hints_no_op_without_matching_uuid() {
        let msgs = vec![outgoing(uuid_a(), 50, "hi there", SendStatus::Delivered)];
        let mut v = rebuild_summaries(&msgs, &HashMap::new());
        let mut hints = HashMap::new();
        hints.insert(uuid_b(), "swordfish99".to_string());
        apply_username_hints(&mut v, &hints);
        assert!(v[0].display_name.starts_with("uuid:"), "hint for a different uuid must not apply");
    }

    #[test]
    fn short_uuid_label_from_raw_handles_both_uuid_forms() {
        assert_eq!(short_uuid_label_from_raw("caa0817c-396f-4f56-bb38-837eb29446a4"), "uuid:caa0817c");
        assert_eq!(short_uuid_label_from_raw("caa0817c396f4f56bb38837eb29446a4"), "uuid:caa0817c");
    }

    #[test]
    fn rebuild_status_reflects_latest_message() {
        let msgs = vec![
            outgoing(uuid_a(), 100, "first", SendStatus::Delivered),
            outgoing(uuid_a(), 200, "second", SendStatus::Failed),
        ];
        let v = rebuild_summaries(&msgs, &HashMap::new());
        assert_eq!(v[0].last_msg_status, SendStatus::Failed);
    }
}
