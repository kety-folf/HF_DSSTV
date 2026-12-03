//! The "⋯" menu's file jobs: Export transmission (WAV) and Decode audio file. Both reuse the
//! CLI's `tx` / `rx` code (as the Python app reuses its CLI), run on a background thread and
//! catch panics: a hostile file (claxon can panic on a malformed FLAC) gives an error, never a
//! dead app. Nothing here touches a rig or a sound card.
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::Mutex;

use hfstation::picture::SizePreset;
use hftools::cmd_audio::{cmd_rx, cmd_tx, TxOpts};
use hftools::live::Io;

/// Python `export_argv`: the GUI exports as 16-row strips.
pub const EXPORT_STRIP_ROWS: u32 = 16;

#[derive(Clone, Debug, PartialEq)]
pub struct FileResult {
    /// "export" or "decode"
    pub what: &'static str,
    pub ok: bool,
    /// The CLI's output lines (or the error), for the log.
    pub text: String,
}

/// Collects the CLI's output lines.
#[derive(Default)]
struct Capture(Mutex<Vec<String>>);

impl Io for Capture {
    fn out(&self, line: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(line.to_string());
    }
    fn err(&self, line: &str) {
        self.out(line);
    }
}

impl Capture {
    fn text(&self) -> String {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).join("\n")
    }
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".into())
}

/// Run a CLI command with captured output; an `Err` or a panic is a failed result.
fn run(what: &'static str, f: impl FnOnce(&Capture) -> Result<i32, hftools::CliError>) -> FileResult {
    let cap = Capture::default();
    let r = catch_unwind(AssertUnwindSafe(|| f(&cap)));
    let mut text = cap.text();
    let push = |text: &mut String, line: String| {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&line);
    };
    let ok = match r {
        Ok(Ok(0)) => true,
        Ok(Ok(code)) => {
            if text.is_empty() {
                push(&mut text, format!("{what} exit {code}"));
            }
            false
        }
        Ok(Err(e)) => {
            push(&mut text, format!("error: {e}"));
            false
        }
        Err(p) => {
            push(&mut text, format!("error: could not {what} the file (internal error: {})", panic_text(&*p)));
            false
        }
    };
    FileResult { what, ok, text }
}

pub struct ExportJob {
    pub image: PathBuf,
    pub out: PathBuf,
    pub call: String,
    pub profile: String,
    pub preset: SizePreset,
    pub quality: u8,
    /// 0-1, as in the config
    pub redundancy: f64,
    pub center_hz: f64,
}

/// The CLI `tx` with the GUI's choices (16-row strips, as Python's export).
pub fn export_transmission(j: &ExportJob) -> FileResult {
    let opts = TxOpts {
        image: j.image.to_string_lossy().into_owned(),
        out: j.out.to_string_lossy().into_owned(),
        call: j.call.clone(),
        profile: j.profile.to_uppercase(),
        preset: j.preset,
        quality: j.quality,
        strips: EXPORT_STRIP_ROWS,
        redundancy: j.redundancy * 100.0,
        center: j.center_hz,
    };
    run("export", |io| cmd_tx(&opts, io))
}

/// The CLI `rx`: pictures go to `outdir` (the received folder, so the gallery shows them).
pub fn decode_audio_file(input: &std::path::Path, outdir: &std::path::Path, center_hz: f64) -> FileResult {
    let (i, o) = (input.to_string_lossy().into_owned(), outdir.to_string_lossy().into_owned());
    run("decode", |io| cmd_rx(&i, &o, center_hz, io))
}

/// Run `f` on a named background thread; the result arrives on the returned channel. If the
/// thread cannot be started or sends nothing, the channel closes: callers treat that as a
/// failure.
pub fn spawn_job(name: &str, f: impl FnOnce() -> FileResult + Send + 'static) -> Receiver<FileResult> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new().name(name.to_string()).spawn(move || {
        let _ = tx.send(f());
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_in_the_decoder_is_an_error_not_a_crash() {
        let r = run("decode", |_| panic!("claxon: index out of bounds"));
        assert!(!r.ok);
        assert!(r.text.contains("internal error: claxon: index out of bounds"), "{}", r.text);
    }

    #[test]
    fn a_hostile_flac_file_gives_an_error() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("bad.flac");
        let mut bytes = b"fLaC\x00\x00\x00\x22".to_vec();
        bytes.extend((0..200u32).map(|i| (i * 37 % 251) as u8));
        std::fs::write(&f, bytes).unwrap();
        let r = spawn_job("t", move || decode_audio_file(&f, &d.path().join("out"), 1500.0)).recv().unwrap();
        assert!(!r.ok);
        assert!(r.text.starts_with("error:"), "{}", r.text);
    }

    #[test]
    fn decode_output_is_captured() {
        let d = tempfile::tempdir().unwrap();
        let wav = d.path().join("silence.wav");
        hfstation::audiofile::write_audio(&wav, &vec![0.0f32; 8000], 8000).unwrap();
        let r = decode_audio_file(&wav, &d.path().join("out"), 1500.0);
        assert!(!r.ok, "nothing to decode in silence");
        assert_eq!(r.text, "0 frames decoded, 0 picture(s) complete");
    }
}