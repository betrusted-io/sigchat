use uuid::Uuid;

const FACE_KEY: char = '😊';
const FACES: [char; 5] = ['😃', '😒', '🤔', '😅', '🤣'];

type Key = (char, Option<Uuid>);

#[derive(Default)]
pub struct Draft {
    typed: Vec<Key>,
    entered: Vec<Key>,
}

impl Draft {
    pub fn key(&mut self, key: char, thread: Option<Uuid>) {
        match key {
            '\u{0}' | '\u{11}'..='\u{14}' | '←' | '→' | '↑' | '↓' => {}
            '\u{8}' => {
                self.typed.pop();
            }
            '\r' if self.typed.is_empty() => {}
            '\r' => self.entered = std::mem::take(&mut self.typed),
            _ => self.typed.push((key, thread)),
        }
    }

    pub fn take_entered(&mut self) -> Vec<Key> { std::mem::take(&mut self.entered) }
}

pub fn typed_in(keys: &[Key], line: &str, thread: Uuid) -> bool {
    // A face comes from the system's menu: sigchat sees the key that opens
    // the menu, not which face was picked, if any.
    let faces_here = keys.iter().all(|(k, t)| *k != FACE_KEY || *t == Some(thread));
    let mut keys = keys.iter().rev();
    line.chars().rev().all(|c| {
        let key = if FACES.contains(&c) { FACE_KEY } else { c };
        (key != FACE_KEY || faces_here)
            && keys.find(|(k, _)| *k == key || *k != FACE_KEY) == Some(&(key, Some(thread)))
    }) && keys.all(|(k, _)| *k == FACE_KEY)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALICE: Uuid = Uuid::from_u128(1);
    const BOB: Uuid = Uuid::from_u128(2);

    fn keys(draft: &mut Draft, keys: &str, thread: Option<Uuid>) {
        keys.chars().for_each(|k| draft.key(k, thread));
    }

    fn sent(draft: &mut Draft, line: &str, thread: Uuid) -> bool {
        typed_in(&draft.take_entered(), line, thread)
    }

    #[test]
    fn a_line_typed_in_the_thread_is_its_own() {
        let mut d = Draft::default();
        keys(&mut d, "helpo\u{8}\u{8}lo↑\r", Some(ALICE));
        keys(&mut d, "next", Some(ALICE));
        assert!(sent(&mut d, "hello", ALICE));
        keys(&mut d, "\r", Some(ALICE));
        assert!(sent(&mut d, "next", ALICE));
    }

    #[test]
    fn a_line_typed_in_another_thread_or_on_the_list_is_refused() {
        for elsewhere in [Some(ALICE), None] {
            let mut d = Draft::default();
            keys(&mut d, "for alice", elsewhere);
            keys(&mut d, "\u{12}↑→\r", Some(BOB));
            assert!(!sent(&mut d, "for alice", BOB));
        }
    }

    #[test]
    fn a_line_typed_partly_elsewhere_is_refused() {
        let mut d = Draft::default();
        keys(&mut d, "for ", Some(ALICE));
        keys(&mut d, "bob\r", Some(BOB));
        assert!(!sent(&mut d, "for bob", BOB));

        keys(&mut d, "hello", Some(ALICE));
        keys(&mut d, "\u{8}\u{8}\u{8}\u{8}\u{8}other", Some(BOB));
        keys(&mut d, "\r", Some(ALICE));
        assert!(!sent(&mut d, "other", ALICE));
    }

    #[test]
    fn a_line_from_another_app_is_refused() {
        let mut d = Draft::default();
        keys(&mut d, "\r", Some(BOB));
        assert!(!sent(&mut d, "wlan status", BOB));
        keys(&mut d, " hi\r", Some(BOB));
        assert!(!sent(&mut d, "wlan status hi", BOB));
    }

    #[test]
    fn a_line_from_another_app_that_ends_an_earlier_one_is_refused() {
        let mut d = Draft::default();
        keys(&mut d, "tools", Some(BOB));
        keys(&mut d, "\r", Some(BOB));
        assert!(!sent(&mut d, "ls", BOB));
        keys(&mut d, "hello\r", Some(BOB));
        assert!(sent(&mut d, "hello", BOB));
    }

    #[test]
    fn a_line_entered_on_the_list_leaves_no_keys() {
        let mut d = Draft::default();
        keys(&mut d, "status\r", Some(BOB));
        d.take_entered();
        keys(&mut d, "\r", Some(BOB));
        assert!(!sent(&mut d, "status", BOB));
    }

    #[test]
    fn a_face_belongs_to_the_thread_its_menu_was_opened_in() {
        let mut d = Draft::default();
        keys(&mut d, "a😊b😊c\r", Some(ALICE));
        assert!(sent(&mut d, "a😃bc", ALICE));
        keys(&mut d, "😊", Some(ALICE));
        keys(&mut d, "\r", Some(BOB));
        assert!(!sent(&mut d, "😃", BOB));
    }

    #[test]
    fn a_face_that_may_be_from_another_thread_is_refused() {
        let mut d = Draft::default();
        keys(&mut d, "😊", Some(ALICE));
        keys(&mut d, "😊hi\r", Some(BOB));
        assert!(!sent(&mut d, "😃hi", BOB));

        keys(&mut d, "😊", Some(ALICE));
        keys(&mut d, "hi\r", Some(BOB));
        assert!(sent(&mut d, "hi", BOB));
    }
}
