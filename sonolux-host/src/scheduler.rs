use std::cell::Cell;
use std::thread;
use std::time::{Duration, Instant};

thread_local! {
    static OVERRUNS: Cell<u64> = const {Cell::new(0)};
    static LAST_TICK: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub fn sleep_until_next_frame(period: Duration) {
    let now = Instant::now();
    let next = LAST_TICK.with(|last| match last.get() {
        Some(prev) => prev + period,
        None => now + period,
    });
    if next > now {
        thread::sleep(next - now);
    }
    if now > next {
        OVERRUNS.with(|n| n.set(n.get().saturating_add(1)));
        tracing::debug!(overruns = overruns(), "Frame deadline missed");
    }
    // Skip expired deadlines instead of issuing catch-up frames.
    LAST_TICK.with(|last| last.set(Some(next.max(now))));
}

pub fn overruns() -> u64 {
    OVERRUNS.with(Cell::get)
}

#[cfg(test)]
mod tests {
    #[test]
    fn skips_old_deadlines_after_a_pause() {
        let before = std::time::Instant::now();
        super::LAST_TICK.with(|tick| tick.set(Some(before - std::time::Duration::from_secs(1))));
        super::sleep_until_next_frame(std::time::Duration::from_millis(10));
        assert!(super::LAST_TICK.with(|tick| tick.get().unwrap()) >= before);
        assert!(super::overruns() > 0);
    }
}
