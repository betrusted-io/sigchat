pub fn redact_id(s: &str) -> String {
    const KEEP: usize = 4;
    let n = s.chars().count();
    if n <= KEEP { s.to_string() } else { format!("..{}", s.chars().skip(n - KEEP).collect::<String>()) }
}

#[cfg(feature = "verbose-pii")]
pub fn log_id(s: &str) -> String { s.to_string() }

#[cfg(not(feature = "verbose-pii"))]
pub fn log_id(s: &str) -> String { redact_id(s) }

pub fn redact_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        let id = id_len(rest.as_bytes());
        let list = byte_list_len(rest.as_bytes());
        if id > 0 {
            out.push_str(&redact_id(&rest[..id]));
            rest = &rest[id..];
        } else if list > 0 {
            out.push_str("..");
            rest = &rest[list..];
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

#[cfg(feature = "verbose-pii")]
pub fn log_text(s: &str) -> String { s.to_string() }

#[cfg(not(feature = "verbose-pii"))]
pub fn log_text(s: &str) -> String { redact_text(s) }

#[cfg(feature = "verbose-pii")]
pub fn log_private(s: &str) -> String { format!("\"{}\"", s.replace('\u{a0}', " ").replace('\n', "\\n")) }

#[cfg(not(feature = "verbose-pii"))]
pub fn log_private(s: &str) -> String { format!("<{} bytes>", s.len()) }

fn id_len(b: &[u8]) -> usize {
    let hyphenated = b
        .iter()
        .take(36)
        .enumerate()
        .take_while(|(i, c)| match i {
            8 | 13 | 18 | 23 => **c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
        .count();
    if hyphenated >= 14 {
        return hyphenated;
    }
    let hex = b.iter().take_while(|c| c.is_ascii_hexdigit()).count();
    if hex >= 32 {
        return hex;
    }
    if b.first() == Some(&b'+') {
        let digits = b[1..].iter().take_while(|c| c.is_ascii_digit()).count();
        if digits >= 7 {
            return 1 + digits;
        }
    }
    0
}

// Debug output prints a binary service id as a list of 16 or 17 numbers.
fn byte_list_len(b: &[u8]) -> usize {
    if !b.first().is_some_and(|c| c.is_ascii_digit()) {
        return 0;
    }
    let mut digits = 0;
    let list = b
        .iter()
        .take_while(|c| {
            digits = if c.is_ascii_digit() { digits + 1 } else { 0 };
            digits <= 3 && (digits > 0 || matches!(c, b',' | b' '))
        })
        .count();
    if b[..list].iter().filter(|c| **c == b',').count() >= 15 { list } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_uuid_to_last_four() {
        assert_eq!(redact_id("84e2d5a0-1b2c-4d3e-9f00-aabbccddeeff"), "..eeff");
    }

    #[test]
    fn redacts_e164_to_last_four() {
        assert_eq!(redact_id("+15551234567"), "..4567");
    }

    #[test]
    fn short_non_identifier_keys_pass_through() {
        assert_eq!(redact_id("all"), "all");
        assert_eq!(redact_id(""), "");
    }

    #[test]
    fn boundary_length_five_is_redacted() {
        assert_eq!(redact_id("abcde"), "..bcde");
    }

    #[test]
    fn text_keeps_only_the_tail_of_each_identifier() {
        assert_eq!(
            redact_text("Untrusted identity key with ACI:84e2d5a0-1b2c-4d3e-9f00-aabbccddeeff.2"),
            "Untrusted identity key with ACI:..eeff.2"
        );
        assert_eq!(redact_text("phone +15551234567 not in contacts"), "phone ..4567 not in contacts");
        assert_eq!(redact_text("key 84e2d5a01b2c4d3e9f00aabbccddeeff → gone"), "key ..eeff → gone");
        assert_eq!(redact_text("cut 84e2d5a0-1b2c-4d3e…"), "cut ..4d3e…");
    }

    #[test]
    fn text_drops_a_service_id_printed_as_bytes() {
        let id: Vec<u8> = (100..116).collect();
        assert_eq!(redact_text(&format!("source: Some({id:?}), ts: 5")), "source: Some([..]), ts: 5");
    }

    #[test]
    fn text_without_identifiers_is_unchanged() {
        for s in ["", "ts=1790000000000 n=12, 13", "offset +3600", "a-b-c déjà vu", "[1790000000000, 5]"] {
            assert_eq!(redact_text(s), s);
        }
        let receipt = format!("for_ts={:?}", vec![1790000000000u64; 20]);
        assert_eq!(redact_text(&receipt), receipt);
    }

    #[cfg(not(feature = "verbose-pii"))]
    #[test]
    fn log_id_redacts_by_default() {
        assert_eq!(log_id("+15551234567"), "..4567");
    }

    #[cfg(not(feature = "verbose-pii"))]
    #[test]
    fn log_private_gives_only_the_length_by_default() {
        assert_eq!(log_private("see you\nat café"), "<16 bytes>");
        assert_eq!(log_private(""), "<0 bytes>");
    }

    #[cfg(feature = "verbose-pii")]
    #[test]
    fn log_private_gives_the_text_on_one_line_when_asked() {
        assert_eq!(log_private("see\u{a0}you\nat café"), "\"see you\\nat café\"");
    }
}
