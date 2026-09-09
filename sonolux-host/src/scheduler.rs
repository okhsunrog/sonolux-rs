use std::cell::Cell;
use std::thread;
use std::time::{Duration, Instant};

thread_local! {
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
    // Tick-aligned: anchor to scheduled "next" to avoid drift
    LAST_TICK.with(|last| last.set(Some(next.max(now))));
}
