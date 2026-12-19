use presage::libsignal_service::content::{Content, ContentBody, Metadata};
use presage::libsignal_service::proto;
use presage::libsignal_service::protocol::{DeviceId, ServiceId};

#[derive(Clone, PartialEq, Eq)]
pub struct DisplayPost {
    pub author: String,
    pub timestamp: u64,
    pub text: String,
    pub group: bool,
    pub outgoing: bool,
}

pub const OUTBOUND_AUTHOR: &str = "You";

pub fn post_from_stored(content: &Content, local_aci: &str) -> Option<DisplayPost> {
    let ts = content.metadata.timestamp;
    let sender = content.metadata.sender.service_id_string();
    match &content.body {
        ContentBody::DataMessage(dm) => {
            let outgoing = sender == local_aci;
            Some(display_post(dm, ts, outgoing, &sender, false))
        }
        ContentBody::SynchronizeMessage(sync) => {
            let sent = sync.sent.as_ref()?;
            if let Some(dm) = sent.message.as_ref() {
                Some(display_post(dm, ts, true, &sender, false))
            } else if let Some(dm) =
                sent.edit_message.as_ref().and_then(|em| em.data_message.as_ref())
            {
                Some(display_post(dm, ts, true, &sender, true))
            } else {
                None
            }
        }
        ContentBody::EditMessage(em) => {
            let dm = em.data_message.as_ref()?;
            let outgoing = sender == local_aci;
            Some(display_post(dm, ts, outgoing, &sender, true))
        }
        _ => None,
    }
}

pub fn stored_from_user_text(
    local: ServiceId,
    destination: ServiceId,
    device_id: DeviceId,
    timestamp_ms: u64,
    body: &str,
) -> Content {
    Content {
        metadata: Metadata {
            sender: local,
            destination,
            sender_device: device_id,
            server_guid: None,
            timestamp: timestamp_ms,
            needs_receipt: false,
            unidentified_sender: false,
            was_plaintext: false,
        },
        body: ContentBody::DataMessage(proto::DataMessage {
            body: Some(body.to_string()),
            timestamp: Some(timestamp_ms),
            ..Default::default()
        }),
    }
}

fn display_post(
    dm: &proto::DataMessage,
    timestamp: u64,
    outgoing: bool,
    sender: &str,
    edited: bool,
) -> DisplayPost {
    DisplayPost {
        author: if outgoing { OUTBOUND_AUTHOR.to_string() } else { sender.to_string() },
        timestamp,
        text: render_text(dm, edited),
        group: dm.group_v2.is_some(),
        outgoing,
    }
}

fn render_text(dm: &proto::DataMessage, edited: bool) -> String {
    let mut text = if let Some(body) = dm.body.as_ref().filter(|b| !b.is_empty()) {
        body.to_string()
    } else if dm.delete.is_some() {
        "[message deleted]".to_string()
    } else if let Some(reaction) = dm.reaction.as_ref() {
        match reaction.emoji.as_deref() {
            Some(e) => format!("[reaction {}]", e),
            None => "[reaction]".to_string(),
        }
    } else if dm.sticker.is_some() {
        "[sticker]".to_string()
    } else if !dm.attachments.is_empty() {
        String::new()
    } else {
        "[unsupported message]".to_string()
    };
    if !dm.attachments.is_empty() {
        if !text.is_empty() {
            text.push(' ');
        }
        match dm.attachments.len() {
            1 => text.push_str("[attachment]"),
            n => text.push_str(&format!("[{} attachments]", n)),
        }
    }
    if edited {
        text.push_str(" (edited)");
    }
    if text.len() > chat::POST_TEXT_MAX {
        let mut cut = chat::POST_TEXT_MAX - 3;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("...");
    }
    text
}

#[cfg(test)]
mod tests {
    use std::convert::TryFrom;

    use presage::libsignal_service::prelude::Uuid;
    use presage::libsignal_service::protocol::Aci;

    use super::*;

    const LOCAL: &str = "00000000-0000-4000-8000-0000000000aa";
    const PEER: &str = "00000000-0000-4000-8000-0000000000bb";

    fn service_id(uuid: &str) -> ServiceId {
        ServiceId::Aci(Aci::from_uuid_bytes(Uuid::parse_str(uuid).unwrap().into_bytes()))
    }

    fn content(sender: &str, ts: u64, body: ContentBody) -> Content {
        Content {
            metadata: Metadata {
                sender: service_id(sender),
                destination: service_id(LOCAL),
                sender_device: DeviceId::try_from(2u32).unwrap(),
                server_guid: None,
                timestamp: ts,
                needs_receipt: false,
                unidentified_sender: false,
                was_plaintext: false,
            },
            body,
        }
    }

    fn text_dm(body: &str) -> proto::DataMessage {
        proto::DataMessage { body: Some(body.to_string()), ..Default::default() }
    }

    #[test]
    fn inbound_text_becomes_post() {
        let c = content(PEER, 1_755_000_000_123, ContentBody::DataMessage(text_dm("hi there")));
        let p = post_from_stored(&c, LOCAL).unwrap();
        assert_eq!(p.author, PEER);
        assert_eq!(p.timestamp, 1_755_000_000_123);
        assert_eq!(p.text, "hi there");
        assert!(!p.group);
        assert!(!p.outgoing);
    }

    #[test]
    fn own_send_is_outgoing_you() {
        let c = content(LOCAL, 42, ContentBody::DataMessage(text_dm("from me")));
        let p = post_from_stored(&c, LOCAL).unwrap();
        assert_eq!(p.author, OUTBOUND_AUTHOR);
        assert!(p.outgoing);
    }

    #[test]
    fn group_context_sets_group_flag() {
        let mut dm = text_dm("group hello");
        dm.group_v2 =
            Some(proto::GroupContextV2 { master_key: Some(vec![7u8; 32]), ..Default::default() });
        let c = content(PEER, 1, ContentBody::DataMessage(dm));
        let p = post_from_stored(&c, LOCAL).unwrap();
        assert!(p.group);
    }

    #[test]
    fn sync_sent_transcript_is_outgoing() {
        let sync = proto::SyncMessage {
            sent: Some(proto::sync_message::Sent {
                destination_service_id: Some(PEER.to_string()),
                timestamp: Some(99),
                message: Some(text_dm("sent elsewhere")),
                ..Default::default()
            }),
            ..Default::default()
        };
        let c = content(LOCAL, 100, ContentBody::SynchronizeMessage(sync));
        let p = post_from_stored(&c, LOCAL).unwrap();
        assert!(p.outgoing);
        assert_eq!(p.author, OUTBOUND_AUTHOR);
        assert_eq!(p.text, "sent elsewhere");
        assert_eq!(p.timestamp, 100);
    }

    #[test]
    fn attachment_only_renders_placeholder() {
        let dm = proto::DataMessage {
            attachments: vec![proto::AttachmentPointer::default(); 2],
            ..Default::default()
        };
        let c = content(PEER, 5, ContentBody::DataMessage(dm));
        assert_eq!(post_from_stored(&c, LOCAL).unwrap().text, "[2 attachments]");
    }

    #[test]
    fn receipts_and_typing_render_nothing() {
        for body in [
            ContentBody::ReceiptMessage(proto::ReceiptMessage::default()),
            ContentBody::TypingMessage(proto::TypingMessage::default()),
            ContentBody::NullMessage(proto::NullMessage::default()),
        ] {
            assert!(post_from_stored(&content(PEER, 7, body), LOCAL).is_none());
        }
    }

    #[test]
    fn outbound_round_trips_through_stored_form() {
        let c = stored_from_user_text(
            service_id(LOCAL),
            service_id(PEER),
            DeviceId::try_from(2u32).unwrap(),
            123_456,
            "typed on the precursor",
        );
        assert_eq!(c.metadata.timestamp, 123_456);
        let p = post_from_stored(&c, LOCAL).unwrap();
        assert_eq!(p.author, OUTBOUND_AUTHOR);
        assert_eq!(p.timestamp, 123_456);
        assert_eq!(p.text, "typed on the precursor");
        assert!(p.outgoing);
        assert!(!p.group);
    }

    #[test]
    fn oversized_body_truncates_at_post_text_max() {
        let long = "x".repeat(chat::POST_TEXT_MAX + 100);
        let c = content(PEER, 9, ContentBody::DataMessage(text_dm(&long)));
        let text = post_from_stored(&c, LOCAL).unwrap().text;
        assert_eq!(text.len(), chat::POST_TEXT_MAX);
        assert!(text.ends_with("..."));
    }
}
