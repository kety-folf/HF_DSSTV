//! The app log: the lines the log panel shows, plus `desktop.log` beside `config.json` for the
//! lines that matter after a crash (panics and station-thread deaths).
//!
//! [`install_panic_hook`] makes every panic, on any thread, land here (and in the file) before
//! the default hook prints it to stderr, which a windowed app on Windows does not have.
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// Lines kept for the log panel.
pub const MAX_LINES: usize = 2000;
/// `desktop.log` is started afresh when it grows past this.
pub const MAX_FILE_BYTES: u64 = 1 << 20;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// UTC "HH:MM:SS" of now.
pub fn utc_hms() -> String {
    let s = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("{:02}:{:02}:{:02}", (s / 3600) % 24, (s / 60) % 60, s % 60)
}

#[derive(Default)]
struct Inner {
    lines: VecDeque<String>,
    /// lines ever added (so a reader can tell what is new)
    total: u64,
}

/// Shared, thread-safe log. Clones are handles to the same log.
#[derive(Clone, Default)]
pub struct AppLog {
    inner: Arc<Mutex<Inner>>,
    file: Option<Arc<PathBuf>>,
}

impl AppLog {
    /// `file`: where [`AppLog::persist`] lines also go (`None`: memory only, as in tests).
    pub fn new(file: Option<PathBuf>) -> Self {
        AppLog { inner: Arc::default(), file: file.map(Arc::new) }
    }

    /// Add a line for the log panel.
    pub fn add(&self, msg: &str) {
        let line = format!("{} {msg}", utc_hms());
        let mut g = lock(&self.inner);
        g.lines.push_back(line);
        g.total += 1;
        while g.lines.len() > MAX_LINES {
            g.lines.pop_front();
        }
    }

    /// Add a line and append it to the log file too (for crashes and the station thread).
    pub fn persist(&self, msg: &str) {
        self.add(msg);
        if let Some(path) = &self.file {
            append_line(path, &format!("{} {}", utc_date_time(), msg));
        }
    }

    /// (lines ever added, the kept lines).
    pub fn snapshot(&self) -> (u64, Vec<String>) {
        let g = lock(&self.inner);
        (g.total, g.lines.iter().cloned().collect())
    }

    pub fn last(&self) -> Option<String> {
        lock(&self.inner).lines.back().cloned()
    }
}

/// UTC "YYYY-MM-DD HH:MM:SS" (civil date from days since 1970, Howard Hinnant's algorithm).
pub fn utc_date_time() -> String {
    let s = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", rem / 3600, (rem / 60) % 60, rem % 60)
}

fn append_line(path: &Path, line: &str) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_FILE_BYTES) {
        let _ = std::fs::remove_file(path);
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

/// The crates whose `log` warnings reach the app log (the GUI and GPU crates' chatter does not).
const LOGGED_CRATES: [&str; 4] = ["hfaudio", "hfrig", "hfstation", "hftools"];

/// `log` records (warnings and errors) from [`LOGGED_CRATES`], into an [`AppLog`].
struct Bridge(AppLog);

impl log::Log for Bridge {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Warn && LOGGED_CRATES.iter().any(|c| m.target().starts_with(c))
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            self.0.persist(&format!("{}: {}", r.level().as_str().to_lowercase(), r.args()));
        }
    }
    fn flush(&self) {}
}

/// Send the sound-card and rig libraries' warnings (device unplugged, input overruns) to `log`
/// and its file; without a logger they went nowhere. Only the first call installs.
pub fn install_logger(log: AppLog) {
    if log::set_boxed_logger(Box::new(Bridge(log))).is_ok() {
        log::set_max_level(log::LevelFilter::Warn);
    }
}

/// Route every panic (any thread) to `log` (and its file), then to the previous hook.
pub fn install_panic_hook(log: AppLog) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed").to_string();
        let payload = info.payload();
        let msg = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".into());
        let at = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
        log.persist(&format!("internal error: panic in thread '{name}'{at}: {msg}"));
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_warnings_reach_the_log_but_gui_chatter_does_not() {
        use log::Log;
        let app = AppLog::new(None);
        let b = Bridge(app.clone());
        let rec = |target: &'static str, level| {
            b.log(&log::Record::builder().target(target).level(level).args(format_args!("x {target}")).build())
        };
        rec("hfaudio", log::Level::Error);
        rec("hfaudio::cpal", log::Level::Warn);
        rec("hfaudio", log::Level::Info); // below warn
        rec("wgpu_core::device", log::Level::Warn); // not ours
        let (_, lines) = app.snapshot();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].ends_with("error: x hfaudio"));
        assert!(lines[1].ends_with("warn: x hfaudio::cpal"));
    }

    #[test]
    fn keeps_the_last_lines() {
        let log = AppLog::new(None);
        for i in 0..(MAX_LINES + 5) {
            log.add(&format!("line {i}"));
        }
        let (total, lines) = log.snapshot();
        assert_eq!(total, (MAX_LINES + 5) as u64);
        assert_eq!(lines.len(), MAX_LINES);
        assert!(lines[0].ends_with("line 5"));
    }

    #[test]
    fn date_is_civil() {
        let s = utc_date_time();
        assert_eq!(s.len(), 19);
        assert!(s.starts_with("20"));
    }
}
