use std::convert::TryInto;
use std::net::SocketAddr;
use std::time::Duration;

const BUILD_MS: u64 = match u64::from_str_radix(env!("SIGCHAT_BUILD_UNIX_S"), 10) {
    Ok(s) => s * 1000,
    Err(_) => panic!("SIGCHAT_BUILD_UNIX_S is not a number"),
};
const MAX_AFTER_BUILD_MS: u64 = 5 * 365 * 86_400_000;
const FAR_OFF_MS: u64 = 5 * 60_000;
const AGREE_MS: u64 = 5_000;

const NTP_UNIX_OFFSET_S: u64 = 2_208_988_800;

type Nonce = [u8; 8];

#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Keep,
    Set(u64),
    Ask { old_ms: u64, new_ms: u64 },
    Refuse(&'static str),
}

/// The answers are not authenticated: whoever controls the network can
/// choose any time these bounds allow.
fn decide(now_ms: Option<u64>, first_ms: u64, second_ms: u64, between: Duration, build_ms: u64) -> Decision {
    let expected_ms = first_ms.saturating_add(between.as_millis() as u64);
    if expected_ms.abs_diff(second_ms) > AGREE_MS {
        return Decision::Refuse("two answers disagree");
    }
    if second_ms < build_ms {
        return Decision::Refuse("answer is before the build");
    }
    if second_ms > build_ms.saturating_add(MAX_AFTER_BUILD_MS) {
        return Decision::Refuse("answer is too long after the build");
    }
    match now_ms {
        Some(now_ms) if now_ms.abs_diff(second_ms) <= FAR_OFF_MS => Decision::Keep,
        Some(old_ms) => Decision::Ask { old_ms, new_ms: second_ms },
        None => Decision::Set(second_ms),
    }
}

/// The time to set, if any. `waited` is the time since the clock showed `old_ms`.
fn answered(
    yes: bool,
    old_ms: u64,
    new_ms: u64,
    now_ms: Option<u64>,
    waited: Duration,
) -> Result<Option<u64>, &'static str> {
    if !yes {
        return Ok(None);
    }
    let waited_ms = waited.as_millis() as u64;
    let expected_ms = old_ms.saturating_add(waited_ms);
    if now_ms.is_none_or(|now_ms| now_ms.abs_diff(expected_ms) > AGREE_MS) {
        return Err("the clock changed or the device slept before the answer");
    }
    Ok(Some(new_ms.saturating_add(waited_ms)))
}

fn request(nonce: &Nonce) -> [u8; 48] {
    let mut pkt = [0u8; 48];
    pkt[0] = 0x23;
    pkt[40..48].copy_from_slice(nonce);
    pkt
}

fn parse_reply(reply: &[u8], nonce: &Nonce) -> Option<u64> {
    if reply.len() < 48 {
        return None;
    }
    let leap = reply[0] >> 6;
    let mode = reply[0] & 0x7;
    let stratum = reply[1];
    if leap == 3 || mode != 4 || !(1..=15).contains(&stratum) || reply[24..32] != nonce[..] {
        return None;
    }
    let secs = u32::from_be_bytes(reply[40..44].try_into().unwrap());
    let frac = u32::from_be_bytes(reply[44..48].try_into().unwrap());
    let unix_s = u64::from(secs).checked_sub(NTP_UNIX_OFFSET_S)?;
    Some(unix_s * 1000 + ((u64::from(frac) * 1000) >> 32))
}

fn server(addresses: &[SocketAddr], query_no: usize) -> Option<SocketAddr> {
    addresses.iter().cycle().nth(query_no).copied()
}

fn next_pause(pause: Duration) -> Duration { (pause * 2).min(Duration::from_secs(600)) }

fn utc_text(ms: u64) -> String {
    let (year, month, day) = crate::civil_from_days((ms / 86_400_000) as i64);
    let minutes = ms % 86_400_000 / 60_000;
    format!("{}-{:02}-{:02} {:02}:{:02} UTC", year, month, day, minutes / 60, minutes % 60)
}

pub fn question(old_ms: u64, new_ms: u64) -> String {
    format!(
        "sigchat: Change the clock?\n\n\
         This device: {}\nNetwork: {}\n\n\
         The network time comes from a time server that is not authenticated: \
         whoever controls the network can choose it. Compare it with a watch, \
         allowing for your time zone. \
         If you are not sure, choose No.",
        utc_text(old_ms),
        utc_text(new_ms)
    )
}

pub fn notice(new_ms: u64) -> String {
    format!(
        "sigchat: The clock was not set and has been set from the network.\n\n\
         Now: {}\n\n\
         The time server is not authenticated. If this time is wrong, \
         correct it with Set time in Preferences.",
        utc_text(new_ms)
    )
}

#[cfg(target_os = "xous")]
pub fn spawn(main_cid: xous::CID) {
    if let Err(e) =
        std::thread::Builder::new().name("sigchat-clock".into()).spawn(move || device::run(main_cid))
    {
        log::warn!("sigchat/clock: thread spawn failed: {e:?}");
    }
}

#[cfg(target_os = "xous")]
mod device {
    use std::io::{Error, ErrorKind, Result};
    use std::net::{ToSocketAddrs, UdpSocket};
    use std::time::Instant;

    use num_traits::ToPrimitive;
    use xous::Message;

    use super::*;

    const TIME_SERVER: &str = "pool.ntp.org:123";
    // TimeOp in xous-core's services/dns/src/time.rs, fixed there because libstd uses them.
    const SET_UTC_TIME_MS: usize = 2;
    const WALL_CLOCK_TIME_INIT: usize = 6;

    pub fn run(main_cid: xous::CID) {
        // Until the PDDB is mounted the time service calls every clock unset and drops a new time.
        let pddb = pddb::PddbMountPoller::new();
        while !pddb.is_mounted_nonblocking() {
            std::thread::sleep(Duration::from_secs(1));
        }
        let time_cid = xous::connect(xous::SID::from_bytes(b"timeserverpublic").unwrap()).unwrap();
        let mut pause = Duration::from_secs(5);
        let mut query_no = 0;
        let (old_ms, new_ms) = loop {
            std::thread::sleep(pause);
            match check(time_cid, query_no) {
                Ok(None) => return,
                Ok(Some(change)) => break change,
                Err(e) => log::info!("sigchat/clock: not checked: {}", e),
            }
            pause = next_pause(pause);
            query_no += 2;
        };
        log::warn!(
            "sigchat/clock: set from {} to {}",
            old_ms.map(utc_text).unwrap_or_else(|| "unset".to_string()),
            utc_text(new_ms)
        );
        xous::send_message(
            main_cid,
            Message::new_scalar(crate::api::SigchatOp::ClockSet.to_usize().unwrap(), 0, 0, 0, 0),
        )
        .ok();
        if old_ms.is_none() {
            let xns = xous_names::XousNames::new().unwrap();
            if let Err(e) = modals::Modals::new(&xns).and_then(|m| m.show_notification(&notice(new_ms), None))
            {
                log::warn!("sigchat/clock: notice failed: {e:?}");
            }
        }
    }

    fn check(time_cid: xous::CID, query_no: usize) -> Result<Option<(Option<u64>, u64)>> {
        let first_ms = query(query_no)?;
        let received = Instant::now();
        let second_ms = query(query_no + 1)?;
        let old_ms = clock(time_cid)?;
        let new_ms = match decide(old_ms, first_ms, second_ms, received.elapsed(), BUILD_MS) {
            Decision::Keep => {
                log::info!("sigchat/clock: agrees with the network, left alone");
                return Ok(None);
            }
            Decision::Refuse(why) => return Err(Error::new(ErrorKind::InvalidData, why)),
            Decision::Set(ms) => ms,
            Decision::Ask { old_ms, new_ms } => match ask(time_cid, old_ms, new_ms)? {
                Some(ms) => ms,
                None => return Ok(None),
            },
        };
        xous::send_message(
            time_cid,
            Message::new_scalar(
                SET_UTC_TIME_MS,
                (new_ms >> 32) as usize,
                (new_ms & 0xffff_ffff) as usize,
                0,
                0,
            ),
        )
        .map_err(|e| Error::new(ErrorKind::Other, format!("{e:?}")))?;
        match clock(time_cid)? {
            Some(ms) if ms.abs_diff(new_ms) <= FAR_OFF_MS => Ok(Some((old_ms, new_ms))),
            _ => Err(Error::new(ErrorKind::Other, "the time service did not take the time")),
        }
    }

    fn ask(time_cid: xous::CID, old_ms: u64, new_ms: u64) -> Result<Option<u64>> {
        let asked = Instant::now();
        let failed = |e: xous::Error| Error::new(ErrorKind::Other, format!("question failed: {e:?}"));
        let xns = xous_names::XousNames::new().unwrap();
        let modals = modals::Modals::new(&xns).map_err(failed)?;
        let labels = sigchat::no_first_yes_no_labels();
        // Returns once no other modals dialog is open, and keeps others out until the answer.
        modals.add_list(labels.to_vec()).map_err(failed)?;
        let waited_ms = asked.elapsed().as_millis() as u64;
        let (shown_old_ms, shown_new_ms) = (old_ms + waited_ms, new_ms + waited_ms);
        log::warn!(
            "sigchat/clock: question open, device {}, network {}",
            utc_text(shown_old_ms),
            utc_text(shown_new_ms)
        );
        let answer = modals.get_radiobutton(&question(shown_old_ms, shown_new_ms)).map_err(failed)?;
        let yes = answer == labels[1];
        log::warn!("sigchat/clock: question answered, {}", if yes { "yes" } else { "no, left alone" });
        let now_ms = if yes { clock(time_cid)? } else { None };
        answered(yes, old_ms, new_ms, now_ms, asked.elapsed())
            .map_err(|why| Error::new(ErrorKind::Other, why))
    }

    fn clock(time_cid: xous::CID) -> Result<Option<u64>> {
        // The time service finds an impossible time only when asked for it, and then
        // counts the clock as never set.
        let now_ms = crate::unix_now_ms();
        match xous::send_message(time_cid, Message::new_blocking_scalar(WALL_CLOCK_TIME_INIT, 0, 0, 0, 0)) {
            Ok(xous::Result::Scalar1(0)) => Ok(None),
            Ok(xous::Result::Scalar1(_)) => Ok(Some(now_ms)),
            other => Err(Error::new(ErrorKind::Other, format!("time service: {other:?}"))),
        }
    }

    fn query(query_no: usize) -> Result<u64> {
        let addresses: Vec<SocketAddr> = TIME_SERVER.to_socket_addrs()?.collect();
        let server = server(&addresses, query_no)
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "the time server's name has no address"))?;
        let mut rand = [0u8; 10];
        getrandom::fill(&mut rand).map_err(|_| Error::new(ErrorKind::Other, "no entropy"))?;
        let nonce: Nonce = rand[..8].try_into().unwrap();
        // xous-core's net service does not pick a port when asked for port 0.
        let port = 49152 + u16::from_le_bytes([rand[8], rand[9]]) % 16384;
        let socket = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], port)))?;
        socket.set_read_timeout(Some(Duration::from_secs(2)))?;
        socket.send_to(&request(&nonce), server)?;
        let mut reply = [0u8; 48];
        let (len, _) = socket.recv_from(&mut reply)?;
        parse_reply(&reply[..len], &nonce)
            .ok_or_else(|| Error::new(ErrorKind::InvalidData, "unusable answer from the time server"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: u64 = 60_000;
    const DAY: u64 = 86_400_000;
    const BUILD: u64 = 1_800_000_000_000;
    const FIVE_YEARS: u64 = 5 * 365 * DAY;
    const TRUE_NOW: u64 = BUILD + 30 * DAY;
    const NONCE: Nonce = [1, 2, 3, 4, 5, 6, 7, 8];

    fn decide_with(now_ms: Option<u64>, answer_ms: u64) -> Decision {
        decide(now_ms, answer_ms - 100, answer_ms, Duration::from_millis(100), BUILD)
    }

    fn reply(secs: u32, frac: u32) -> [u8; 48] {
        let mut r = [0u8; 48];
        r[0] = 0x24;
        r[1] = 1;
        r[24..32].copy_from_slice(&NONCE);
        r[40..44].copy_from_slice(&secs.to_be_bytes());
        r[44..48].copy_from_slice(&frac.to_be_bytes());
        r
    }

    #[test]
    fn a_clock_never_set_is_set() {
        assert_eq!(decide_with(None, TRUE_NOW), Decision::Set(TRUE_NOW));
    }

    #[test]
    fn a_clock_within_five_minutes_is_kept() {
        for now in [TRUE_NOW, TRUE_NOW - 5 * MINUTE, TRUE_NOW + 5 * MINUTE] {
            assert_eq!(decide_with(Some(now), TRUE_NOW), Decision::Keep);
        }
    }

    #[test]
    fn a_clock_far_off_either_way_is_asked_about() {
        for now in [
            0,
            TRUE_NOW - 365 * DAY,
            TRUE_NOW - 5 * MINUTE - 1,
            TRUE_NOW + 5 * MINUTE + 1,
            TRUE_NOW + 3650 * DAY,
            u64::MAX,
        ] {
            assert_eq!(decide_with(Some(now), TRUE_NOW), Decision::Ask { old_ms: now, new_ms: TRUE_NOW });
        }
    }

    #[test]
    fn an_answer_outside_the_bounds_never_moves_the_clock() {
        for now in [None, Some(0), Some(TRUE_NOW), Some(BUILD + 3650 * DAY)] {
            for answer in [100, BUILD - 365 * DAY, BUILD - 1, BUILD + FIVE_YEARS + 1, u64::MAX] {
                assert!(matches!(decide_with(now, answer), Decision::Refuse(_)), "{:?} {}", now, answer);
            }
        }
    }

    #[test]
    fn the_bounds_themselves_are_accepted() {
        for answer in [BUILD, BUILD + FIVE_YEARS] {
            assert_eq!(decide_with(None, answer), Decision::Set(answer));
            assert_eq!(decide_with(Some(0), answer), Decision::Ask { old_ms: 0, new_ms: answer });
        }
    }

    #[test]
    fn a_hostile_answer_never_moves_a_set_clock_without_a_question() {
        for answer in (0..=2_000).map(|day| BUILD - 60 * DAY + day * DAY) {
            assert!(!matches!(decide_with(Some(TRUE_NOW), answer), Decision::Set(_)), "{}", answer);
        }
    }

    #[test]
    fn yes_sets_the_time_that_was_shown_plus_the_wait() {
        let old = TRUE_NOW - 365 * DAY;
        let waited = Duration::from_millis(3 * MINUTE);
        let at = |now| answered(true, old, TRUE_NOW, now, waited);
        assert_eq!(at(Some(old + 3 * MINUTE)), Ok(Some(TRUE_NOW + 3 * MINUTE)));
        assert_eq!(at(Some(old + 3 * MINUTE + 5_000)), Ok(Some(TRUE_NOW + 3 * MINUTE)));
    }

    #[test]
    fn no_changes_nothing() {
        let old = TRUE_NOW - 365 * DAY;
        for now in [None, Some(old), Some(TRUE_NOW)] {
            assert_eq!(answered(false, old, TRUE_NOW, now, Duration::ZERO), Ok(None));
        }
    }

    #[test]
    fn yes_is_void_if_the_clock_changed_while_waiting() {
        let old = TRUE_NOW - 365 * DAY;
        for now in [None, Some(TRUE_NOW), Some(old - 5_001), Some(old + 5_001)] {
            assert!(answered(true, old, TRUE_NOW, now, Duration::ZERO).is_err(), "{:?}", now);
        }
    }

    #[test]
    fn two_answers_must_agree() {
        let between = Duration::from_secs(2);
        let at = |second| decide(None, TRUE_NOW, second, between, BUILD);
        assert_eq!(at(TRUE_NOW + 2_000), Decision::Set(TRUE_NOW + 2_000));
        assert_eq!(at(TRUE_NOW + 7_000), Decision::Set(TRUE_NOW + 7_000));
        assert!(matches!(at(TRUE_NOW + 7_001), Decision::Refuse(_)));
        assert!(matches!(at(TRUE_NOW - 3_001), Decision::Refuse(_)));
        assert!(matches!(at(TRUE_NOW + 365 * DAY), Decision::Refuse(_)));
        assert!(matches!(decide(None, u64::MAX, TRUE_NOW, between, BUILD), Decision::Refuse(_)));
    }

    #[test]
    fn the_build_time_is_compiled_in() {
        assert!(BUILD_MS > 1_700_000_000_000);
    }

    #[test]
    fn request_is_a_client_packet_with_the_nonce() {
        let pkt = request(&NONCE);
        assert_eq!(pkt[0], 0b00_100_011);
        assert!(pkt[1..40].iter().all(|&b| b == 0));
        assert_eq!(pkt[40..48], NONCE);
    }

    #[test]
    fn parse_reply_reads_the_transmit_time() {
        assert_eq!(
            parse_reply(&reply(4_003_344_000, 0x8000_0000), &NONCE),
            Some((4_003_344_000 - NTP_UNIX_OFFSET_S) * 1000 + 500)
        );
        assert_eq!(parse_reply(&reply(2_208_988_800, 0), &NONCE), Some(0));
        assert_eq!(parse_reply(&reply(u32::MAX, u32::MAX), &NONCE), Some(2_085_978_495_999));
    }

    #[test]
    fn parse_reply_refuses_hostile_or_useless_replies() {
        let good = reply(4_003_344_000, 0);
        let with = |at: usize, byte: u8| {
            let mut r = good;
            r[at] = byte;
            r
        };
        assert!(parse_reply(&good, &NONCE).is_some());
        assert!(parse_reply(&[], &NONCE).is_none());
        assert!(parse_reply(&good[..47], &NONCE).is_none());
        assert!(parse_reply(&[0xff; 48], &NONCE).is_none());
        assert!(parse_reply(&with(0, 0xe4), &NONCE).is_none(), "server not synchronized");
        assert!(parse_reply(&with(0, 0x23), &NONCE).is_none(), "client packet");
        assert!(parse_reply(&with(1, 0), &NONCE).is_none(), "kiss of death");
        assert!(parse_reply(&with(1, 16), &NONCE).is_none(), "stratum 16");
        assert!(parse_reply(&with(31, 0), &NONCE).is_none(), "answer to another request");
        assert!(parse_reply(&reply(0, 0), &NONCE).is_none(), "zero time, or after February 2036");
        assert!(parse_reply(&reply(2_208_988_799, u32::MAX), &NONCE).is_none(), "before 1970");
    }

    #[test]
    fn each_query_asks_the_next_address_of_the_name() {
        let addresses = [1, 2, 3, 4].map(|n| SocketAddr::from(([192, 0, 2, n], 123)));
        let asked = |addresses: &[SocketAddr]| [0, 1, 2, 3, 4, 5].map(|n| server(addresses, n).unwrap());
        let [a, b, c, d] = addresses;
        assert_eq!(asked(&addresses), [a, b, c, d, a, b]);
        assert_eq!(asked(&addresses[..1]), [a; 6]);
        assert_eq!(server(&[], 0), None);
    }

    #[test]
    fn pauses_grow_to_ten_minutes() {
        let mut pause = Duration::from_secs(5);
        let mut seen = Vec::new();
        for _ in 0..9 {
            seen.push(pause.as_secs());
            pause = next_pause(pause);
        }
        assert_eq!(seen, [5, 10, 20, 40, 80, 160, 320, 600, 600]);
    }

    #[test]
    fn the_question_names_sigchat_both_times_and_the_source() {
        let text = question(0, BUILD);
        assert!(text.starts_with("sigchat: "), "{}", text);
        assert!(text.contains("This device: 1970-01-01 00:00 UTC\n"), "{}", text);
        assert!(text.contains("Network: 2027-01-15 08:00 UTC\n"), "{}", text);
        assert!(text.contains("time server that is not authenticated"), "{}", text);
        assert!(text.contains("allowing for your time zone"), "{}", text);
        assert!(text.contains("choose No"), "{}", text);
    }

    #[test]
    fn the_notice_names_sigchat_and_the_new_time() {
        let text = notice(BUILD);
        assert!(text.starts_with("sigchat: "), "{}", text);
        assert!(text.contains("Now: 2027-01-15 08:00 UTC"), "{}", text);
    }
}
