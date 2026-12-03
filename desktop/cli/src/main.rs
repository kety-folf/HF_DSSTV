use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use hftools::live::{RealEnv, StdIo, LIVE_ACTIVE};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // While `send` or `listen` runs, Ctrl+C only counts presses: the loop polls the counter,
    // aborts (audio stopped, transmitter un-keyed through the station) and exits. In every other
    // command (and while the station is starting) it ends the process at once, as it would
    // without a handler; nothing is keyed then.
    let stop = Arc::new(AtomicUsize::new(0));
    let handler = stop.clone();
    if let Err(e) = ctrlc::set_handler(move || {
        if LIVE_ACTIVE.load(Ordering::SeqCst) {
            handler.fetch_add(1, Ordering::SeqCst);
        } else {
            std::process::exit(130);
        }
    }) {
        eprintln!("warning: Ctrl+C handler not installed: {e}");
    }
    let code = hftools::run(&args, &RealEnv, &StdIo, &stop);
    std::process::exit(code);
}
