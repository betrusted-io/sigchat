use presage::libsignal_service::content::DataMessage;
use presage::libsignal_service::proto::{AttachmentPointer, attachment_pointer::Flags};

const LONG_TEXT: &str = "text/x-signal-plain";
const LINES_MAX: usize = 8;
const INPUT_SIGNS: [char; 4] = ['\u{2699}', '\u{1F4AC}', '\u{1F4DD}', '\u{2753}'];

pub(crate) fn shown_text(message: &DataMessage) -> String {
    let body = message.body.iter().filter(|b| !b.is_empty()).cloned();
    let mut notes = notes(message);
    let more = notes.len().saturating_sub(LINES_MAX);
    if more > 0 {
        notes.truncate(LINES_MAX);
        notes.push(format!("[{more} more]"));
    }
    body.chain(notes).collect::<Vec<_>>().join("\n")
}

fn notes(message: &DataMessage) -> Vec<String> {
    let mut notes = Vec::new();
    if message.is_view_once() {
        notes.push("[view-once message, see your phone]".to_string());
    } else {
        notes.extend(message.attachments.iter().filter_map(attachment));
    }
    if let Some(sticker) = &message.sticker {
        let emoji = sticker.emoji().replace(INPUT_SIGNS, "");
        let emoji = emoji.trim_start_matches('\u{fe0f}');
        notes.push(format!("[sticker {emoji}]").replace(" ]", "]"));
    }
    if !message.contact.is_empty() {
        notes.push("[contact]".to_string());
    }
    if let Some(poll) = &message.poll_create {
        notes.push(format!("[poll: {} {}]", poll.question(), poll.options.join(" / ")));
    }
    notes
}

fn attachment(pointer: &AttachmentPointer) -> Option<String> {
    let content_type = pointer.content_type();
    if content_type == LONG_TEXT {
        return None;
    }
    let kind = match content_type.split('/').next() {
        _ if pointer.flags() & Flags::VoiceMessage as u32 != 0 => "voice message",
        Some("image") => "photo",
        Some("video") => "video",
        Some("audio") => "audio",
        _ => "file",
    };
    let name = pointer.file_name.as_deref().filter(|n| kind == "file" && !n.is_empty());
    let name = name.map(|n| format!(" {n}"));
    Some(format!("[{kind}{}, {} kB]", name.unwrap_or_default(), pointer.size().div_ceil(1000)))
}

#[cfg(test)]
mod tests {
    use presage::libsignal_service::proto::data_message::{Contact, PollCreate, Reaction, Sticker};

    use super::*;

    fn file(content_type: &str) -> AttachmentPointer {
        AttachmentPointer {
            content_type: Some(content_type.into()),
            size: Some(80_001),
            file_name: Some("plan.pdf".into()),
            ..Default::default()
        }
    }

    fn with(attachments: Vec<AttachmentPointer>, body: &str) -> DataMessage {
        DataMessage { attachments, body: Some(body.into()), ..Default::default() }
    }

    #[test]
    fn a_text_is_shown_as_it_is() {
        assert_eq!(shown_text(&with(vec![], "hello")), "hello");
    }

    #[test]
    fn a_caption_says_that_a_picture_came_with_it() {
        assert_eq!(shown_text(&with(vec![file("image/jpeg")], "look")), "look\n[photo, 81 kB]");
    }

    #[test]
    fn an_attachment_without_text_is_named_by_its_kind() {
        let voice = AttachmentPointer { flags: Some(1), ..file("audio/aac") };
        let unnamed = AttachmentPointer { file_name: Some(String::new()), ..file("application/pdf") };
        for (pointer, line) in [
            (file("image/png"), "[photo, 81 kB]"),
            (file("video/mp4"), "[video, 81 kB]"),
            (file("audio/mpeg"), "[audio, 81 kB]"),
            (voice, "[voice message, 81 kB]"),
            (file("application/pdf"), "[file plan.pdf, 81 kB]"),
            (unnamed, "[file, 81 kB]"),
        ] {
            assert_eq!(shown_text(&with(vec![pointer], "")), line);
        }
    }

    #[test]
    fn the_rest_of_a_long_text_is_not_called_a_file() {
        assert_eq!(shown_text(&with(vec![file(LONG_TEXT)], "start")), "start");
    }

    #[test]
    fn a_view_once_picture_shows_neither_kind_nor_size() {
        let message = DataMessage { is_view_once: Some(true), ..with(vec![file("image/jpeg")], "") };
        assert_eq!(shown_text(&message), "[view-once message, see your phone]");
    }

    #[test]
    fn a_sticker_and_a_poll_are_named() {
        let sticker = |emoji: Option<&str>| DataMessage {
            sticker: Some(Sticker { emoji: emoji.map(Into::into), ..Default::default() }),
            ..Default::default()
        };
        assert_eq!(shown_text(&sticker(Some("\u{1f600}"))), "[sticker \u{1f600}]");
        assert_eq!(shown_text(&sticker(None)), "[sticker]");
        assert_eq!(shown_text(&sticker(Some("\u{2753}"))), "[sticker]", "the app leaves this sign out");
        assert_eq!(shown_text(&sticker(Some("\u{2699}\u{fe0f}"))), "[sticker]", "nor what belongs to it");
        let options = vec!["Mon".to_string(), "Tue".to_string()];
        let poll = PollCreate { question: Some("When?".into()), options, ..Default::default() };
        let message = DataMessage { poll_create: Some(poll), ..Default::default() };
        assert_eq!(shown_text(&message), "[poll: When? Mon / Tue]");
    }

    #[test]
    fn a_shared_contact_is_named() {
        let message = DataMessage { contact: vec![Contact::default()], ..Default::default() };
        assert_eq!(shown_text(&message), "[contact]");
    }

    #[test]
    fn many_attachments_do_not_fill_the_screen() {
        let shown = |number| shown_text(&with(vec![file("image/jpeg"); number], ""));
        assert_eq!(shown(LINES_MAX), ["[photo, 81 kB]"; LINES_MAX].join("\n"));
        assert_eq!(shown(30), format!("{}\n[22 more]", shown(LINES_MAX)));
    }

    #[test]
    fn a_change_without_content_shows_nothing() {
        let timer = DataMessage { flags: Some(2), expire_timer: Some(60), ..Default::default() };
        let reaction = DataMessage { reaction: Some(Reaction::default()), ..Default::default() };
        assert_eq!(shown_text(&timer), "");
        assert_eq!(shown_text(&reaction), "");
    }
}
