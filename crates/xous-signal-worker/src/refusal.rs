use std::time::{Duration, Instant};

use xous_net_bridge::SIGNED_IN_403;

const MIN_REFUSALS: u32 = 5;
const MIN_SPAN: Duration = Duration::from_secs(180);

#[derive(Default)]
pub(crate) struct RefusalWatch {
    count: u32,
    since: Option<Instant>,
    reported: bool,
}

impl RefusalWatch {
    pub(crate) fn accepted(&mut self) { *self = Self::default(); }

    pub(crate) fn should_report(&mut self, err: &str, now: Instant) -> bool {
        if !err.contains(SIGNED_IN_403) {
            self.count = 0;
            self.since = None;
            return false;
        }
        self.count = self.count.saturating_add(1);
        let since = *self.since.get_or_insert(now);
        if self.reported || self.count < MIN_REFUSALS || now.duration_since(since) < MIN_SPAN {
            return false;
        }
        self.reported = true;
        true
    }

    pub(crate) fn count(&self) -> u32 { self.count }

    pub(crate) fn reported(&self) -> bool { self.reported }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO_NETWORK: &str = "transport network error: tls connect: failed to lookup address information";
    const CLOCK_WRONG: &str =
        "transport network error: tls connect: invalid peer certificate: certificate not valid yet";
    const SERVER_DOWN: &str = "transport network error: ws handshake: HTTP error: 503 Service Unavailable";
    const ANONYMOUS_403: &str = "transport network error: ws handshake: HTTP error: 403 Forbidden";

    fn refused() -> String {
        format!("transport network error: ws handshake: HTTP error: 403 Forbidden ({SIGNED_IN_403})")
    }

    fn feed(watch: &mut RefusalWatch, start: Instant, step: u64, errors: &[&str]) -> Vec<usize> {
        (0..errors.len())
            .filter(|&i| watch.should_report(errors[i], start + Duration::from_secs(step * i as u64)))
            .collect()
    }

    #[test]
    fn a_long_run_of_refusals_is_reported_once() {
        let mut watch = RefusalWatch::default();
        assert_eq!(feed(&mut watch, Instant::now(), 30, &[refused().as_str(); 20]), [6]);
        assert!(watch.reported());
    }

    #[test]
    fn many_refusals_in_a_short_time_are_not_enough() {
        let mut watch = RefusalWatch::default();
        assert!(feed(&mut watch, Instant::now(), 1, &[refused().as_str(); 100]).is_empty());
    }

    #[test]
    fn few_refusals_over_a_long_time_are_not_enough() {
        let mut watch = RefusalWatch::default();
        assert!(feed(&mut watch, Instant::now(), 3600, &[refused().as_str(); 4]).is_empty());
    }

    #[test]
    fn other_failures_are_never_reported() {
        for err in [NO_NETWORK, CLOCK_WRONG, SERVER_DOWN, ANONYMOUS_403] {
            let mut watch = RefusalWatch::default();
            assert!(feed(&mut watch, Instant::now(), 60, &[err; 100]).is_empty(), "{err}");
            assert_eq!(watch.count(), 0, "{err}");
        }
    }

    #[test]
    fn any_other_failure_starts_the_run_again() {
        let refused = refused();
        let r = refused.as_str();
        for other in [NO_NETWORK, CLOCK_WRONG, SERVER_DOWN, ANONYMOUS_403] {
            let mut watch = RefusalWatch::default();
            let errors = [r, r, r, r, other, r, r, r, r, r];
            assert_eq!(feed(&mut watch, Instant::now(), 60, &errors), [9], "{other}");
        }
    }

    #[test]
    fn the_time_before_an_outage_does_not_count() {
        let refused = refused();
        let r = refused.as_str();
        let start = Instant::now();
        let mut watch = RefusalWatch::default();
        assert!(feed(&mut watch, start, 1, &[r, NO_NETWORK]).is_empty());
        assert!(feed(&mut watch, start + Duration::from_secs(3600), 1, &[r; 100]).is_empty());
    }

    #[test]
    fn a_success_starts_the_run_again_and_allows_a_new_report() {
        let refused = refused();
        let r = [refused.as_str(); 5];
        let start = Instant::now();
        let mut watch = RefusalWatch::default();
        assert!(feed(&mut watch, start, 60, &r[..4]).is_empty());
        watch.accepted();
        assert_eq!(feed(&mut watch, start + Duration::from_secs(240), 60, &r), [4]);
        watch.accepted();
        assert!(!watch.reported());
        assert_eq!(feed(&mut watch, start + Duration::from_secs(900), 60, &r), [4]);
    }

    #[test]
    fn a_network_failure_after_the_report_does_not_repeat_it() {
        let refused = refused();
        let r = refused.as_str();
        let mut watch = RefusalWatch::default();
        let errors = [r, r, r, r, r, NO_NETWORK, r, r, r, r, r, r];
        assert_eq!(feed(&mut watch, Instant::now(), 60, &errors), [4]);
        assert!(watch.reported());
    }
}
