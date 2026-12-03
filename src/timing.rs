//! Where the time goes. `RIFT_TIME=1` makes rift write each step to stderr
//! (when it ran, from the start of the process, and how long it took), so a
//! slow answer can be read step by step. Off, it costs one check of the
//! environment and a clock read per git call.
use std::sync::OnceLock;
use std::time::Instant;

fn start() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// Is `RIFT_TIME` set?
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        // Read first, so "since the start" counts from here.
        let _ = start();
        std::env::var_os("RIFT_TIME").is_some_and(|v| !v.is_empty() && v != "0")
    })
}

/// Notes that WHAT began at BEGAN and is done now.
pub fn took(what: &str, began: Instant) {
    if !on() {
        return;
    }
    let now = Instant::now();
    eprintln!(
        "rift {:8.2} ms  {what}  (took {:.2} ms)",
        now.duration_since(start()).as_secs_f64() * 1000.0,
        now.duration_since(began).as_secs_f64() * 1000.0
    );
}

/// Notes that WHAT happened now.
pub fn mark(what: &str) {
    if !on() {
        return;
    }
    eprintln!("rift {:8.2} ms  {what}", start().elapsed().as_secs_f64() * 1000.0);
}
