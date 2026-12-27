use std::sync::OnceLock;
use std::time::Instant;

pub fn clock_ms() -> u64 {
    if !cfg!(feature = "timing-marks") {
        return 0;
    }
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub fn mark(moment: &'static str, ts: u64) { mark_at(moment, ts, clock_ms()) }

pub fn mark_at(moment: &'static str, ts: u64, t: u64) {
    if !cfg!(feature = "timing-marks") {
        return;
    }
    tracing::info!("perf/mark: {moment} ts={ts} t={t}");
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "timing-marks")]
    #[test]
    fn the_clock_runs() {
        let before = super::clock_ms();
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(super::clock_ms() >= before + 5);
    }
}
