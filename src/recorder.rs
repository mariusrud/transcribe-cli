//! Recording from the Mac's default input with ffmpeg (AVFoundation).
//!
//! A recording in progress is written to a hidden state folder (`~/.local/state/transcribe/
//! recording/`), never the system temp folder, which macOS empties on restart. It is an ADTS AAC
//! stream, which stays readable however it is cut off, so a crash loses nothing. Stopping remuxes
//! it into an `.m4a` and moves that into the recordings folder (iCloud Drive › Recordings by
//! default), so iCloud only ever uploads a finished file.
//!
//! However the app ends, the recording stops and is saved where it stopped. Esc, Enter and Ctrl-C
//! stop it in the app. For a crash, a kill or a closed terminal, a watchdog (`guard`: this same
//! binary, run detached) sees the app gone, stops ffmpeg cleanly and saves. ffmpeg and the
//! watchdog run in their own process groups, so closing the terminal does not take them down
//! with the app. If even the watchdog could not run (power loss), the next start saves the
//! leftover stream (`pending`).
//!
//! The level meter reads ffmpeg's own RMS measurement, printed every few hundredths of a second.
//! Long silence is called out because a docked Mac with its lid shut records zeros from the
//! built-in microphone without any error (the author's notes).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::config::home;

/// Below this RMS level a stretch counts as silence.
pub const SILENCE_DB: f64 = -70.0;

pub fn state_dir() -> PathBuf {
    std::env::var_os("TRANSCRIBE_STATE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/state/transcribe"))
        .join("recording")
}

#[derive(Default)]
pub struct Level {
    /// Latest RMS in dBFS; `None` until the first reading.
    pub db: Option<f64>,
    pub silent_since: Option<Instant>,
    /// ffmpeg's last few lines that were not level readings, for errors.
    pub log: Vec<String>,
}

/// What a recording is called and when it began, beside its stream, for recovery.
#[derive(Serialize, Deserialize)]
struct Sidecar {
    title: String,
    started: i64,
    /// The app that is recording it; a stream whose app is still running is not a leftover.
    #[serde(default)]
    pid: i32,
}

pub struct Recording {
    pub title: String,
    pub device: String,
    pub started: Instant,
    pub level: Arc<Mutex<Level>>,
    pub stream: PathBuf,
    child: Child,
    stdin: Option<ChildStdin>,
}

/// The default input as macOS names it (System Settings › Sound › Input).
pub fn default_input() -> Option<String> {
    let out = Command::new("/usr/sbin/system_profiler").arg("SPAudioDataType").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut device = None;
    for line in text.lines() {
        let t = line.trim();
        // Device headers sit at eight spaces and end with a colon.
        if line.starts_with("        ") && !line.starts_with("         ") && t.ends_with(':') {
            device = Some(t.trim_end_matches(':').to_string());
        }
        if t == "Default Input Device: Yes" {
            return device;
        }
    }
    None
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl Recording {
    pub fn start(title: &str, dest: &Path) -> Result<Recording> {
        let dir = state_dir();
        std::fs::create_dir_all(&dir)?;
        let stream = dir.join(format!("{title}.aac"));
        if stream.exists() {
            bail!("an unfinished recording called {title} is waiting to be saved");
        }
        let device = default_input().unwrap_or_else(|| "default input".into());
        // `TRANSCRIBE_RECORD_INPUT` replaces the microphone with other ffmpeg input arguments (tests).
        let input: Vec<String> = match std::env::var("TRANSCRIBE_RECORD_INPUT") {
            Ok(s) => s.split_whitespace().map(str::to_string).collect(),
            Err(_) => vec!["-f".into(), "avfoundation".into(), "-i".into(), format!(":{device}")],
        };
        let mut child = Command::new(crate::pipeline::tool("ffmpeg"))
            .args(["-hide_banner", "-nostats", "-y"])
            .args(&input)
            .args([
                "-af",
                "asetnsamples=n=2400,astats=metadata=1:reset=1,ametadata=mode=print:key=lavfi.astats.Overall.RMS_level",
                "-ac",
                "1",
                "-c:a",
                "aac",
                "-b:a",
                "64k",
                // Write each packet as it comes, so a crash loses at most a moment.
                "-flush_packets",
                "1",
                "-f",
                "adts",
            ])
            .arg(&stream)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .context("could not start ffmpeg")?;
        let app = std::process::id() as i32;
        std::fs::write(
            stream.with_extension("json"),
            serde_json::to_string(&Sidecar { title: title.into(), started: unix_now(), pid: app })?,
        )?;
        // The watchdog; if it cannot start, the next start still saves the stream.
        if let Ok(me) = std::env::current_exe() {
            let _ = Command::new(me)
                .arg(GUARD)
                .args([app.to_string(), child.id().to_string()])
                .arg(&stream)
                .arg(title)
                .arg(dest)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn();
        }
        let level = Arc::new(Mutex::new(Level::default()));
        let (lv, stderr) = (level.clone(), child.stderr.take());
        std::thread::spawn(move || {
            let Some(stderr) = stderr else { return };
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let mut g = lv.lock().unwrap();
                match line.split_once("RMS_level=") {
                    Some((_, v)) => {
                        let db = v.trim().parse::<f64>().unwrap_or(f64::NEG_INFINITY);
                        g.db = Some(db);
                        if db < SILENCE_DB {
                            g.silent_since.get_or_insert_with(Instant::now);
                        } else {
                            g.silent_since = None;
                        }
                    }
                    None => {
                        g.log.push(line);
                        let n = g.log.len();
                        if n > 6 {
                            g.log.drain(..n - 6);
                        }
                    }
                }
            }
        });
        let stdin = child.stdin.take();
        Ok(Recording { title: title.into(), device, started: Instant::now(), level, stream, child, stdin })
    }

    /// ffmpeg exited on its own: the microphone could not be opened, or was refused.
    pub fn failed(&mut self) -> Option<String> {
        match self.child.try_wait() {
            Ok(Some(_)) => {
                let log = self.level.lock().unwrap().log.clone();
                let detail = log.iter().rev().find(|l| l.to_lowercase().contains("error")).or(log.last());
                Some(format!(
                    "recording stopped: {}",
                    detail.map(String::as_str).unwrap_or("ffmpeg exited (is microphone access allowed?)")
                ))
            }
            _ => None,
        }
    }

    pub fn bytes(&self) -> u64 {
        std::fs::metadata(&self.stream).map(|m| m.len()).unwrap_or(0)
    }

    /// Stops cleanly (ffmpeg's `q`) and saves into `dest`. The stream stays put if saving fails.
    pub fn stop(mut self, dest: &Path) -> Result<PathBuf> {
        if let Some(mut s) = self.stdin.take() {
            let _ = s.write_all(b"q");
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.child.try_wait()?.is_none() {
            if Instant::now() > deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        finish(&self.stream, &self.title, dest)
    }
}

/// The hidden argument that runs this binary as a recording's watchdog.
pub const GUARD: &str = "__guard";

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 || *libc::__error() == libc::EPERM }
}

/// Watches one recording: when ffmpeg ends, the app has handled it and the watchdog leaves; when
/// the app is gone first, it stops ffmpeg as `q` would (SIGINT) and saves the recording.
pub fn guard(args: &[String]) {
    let [app, ff, stream, title, dest] = args else { return };
    let (Ok(app), Ok(ff)) = (app.parse::<i32>(), ff.parse::<i32>()) else { return };
    loop {
        std::thread::sleep(Duration::from_millis(300));
        if !alive(ff) {
            return;
        }
        if !alive(app) {
            // SAFETY: plain signals to the recording's own ffmpeg.
            unsafe { libc::kill(ff, libc::SIGINT) };
            let deadline = Instant::now() + Duration::from_secs(5);
            while alive(ff) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            if alive(ff) {
                unsafe { libc::kill(ff, libc::SIGKILL) };
            }
            let _ = finish(Path::new(stream), title, Path::new(dest));
            return;
        }
    }
}

/// An unfinished recording found at start-up.
pub struct Pending {
    pub stream: PathBuf,
    pub title: String,
    pub started: Option<i64>,
}

/// Streams left behind. Not counted: one another running copy of the app is still recording,
/// and one touched in the last 15 seconds, which a watchdog may be saving right now.
pub fn pending() -> Vec<Pending> {
    let me = std::process::id() as i32;
    let recent = |p: &Path| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(15))
    };
    let mut out: Vec<Pending> = std::fs::read_dir(state_dir())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "aac"))
        .filter_map(|stream| {
            let side: Option<Sidecar> =
                std::fs::read_to_string(stream.with_extension("json")).ok().and_then(|s| serde_json::from_str(&s).ok());
            let live = side.as_ref().is_some_and(|s| s.pid > 0 && s.pid != me && alive(s.pid));
            if live || recent(&stream) {
                return None;
            }
            Some(Pending {
                title: side
                    .as_ref()
                    .map(|s| s.title.clone())
                    .unwrap_or_else(|| stream.file_stem().unwrap_or_default().to_string_lossy().to_string()),
                started: side.map(|s| s.started),
                stream,
            })
        })
        .collect();
    out.sort_by_key(|p| p.started);
    out
}

/// A free file name in `dest`: `title.m4a`, else `title 2.m4a` and up.
fn free_target(dest: &Path, title: &str) -> PathBuf {
    let first = dest.join(format!("{title}.m4a"));
    if !first.exists() {
        return first;
    }
    (2..).map(|n| dest.join(format!("{title} {n}.m4a"))).find(|p| !p.exists()).unwrap()
}

/// Remuxes a stream into an `.m4a` (no re-encode), moves it into `dest`, and clears the state.
pub fn finish(stream: &Path, title: &str, dest: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dest).with_context(|| format!("could not create {}", dest.display()))?;
    let staged = stream.with_extension("m4a");
    let out = Command::new(crate::pipeline::tool("ffmpeg"))
        .args(["-v", "error", "-y", "-i"])
        .arg(stream)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(&staged)
        .output()
        .context("could not run ffmpeg")?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&staged);
        bail!("could not finish the recording: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let target = free_target(dest, title);
    if std::fs::rename(&staged, &target).is_err() {
        // A different volume: copy, then remove.
        std::fs::copy(&staged, &target).map_err(|e| anyhow!("could not move the recording: {e}"))?;
        let _ = std::fs::remove_file(&staged);
    }
    let _ = std::fs::remove_file(stream);
    let _ = std::fs::remove_file(stream.with_extension("json"));
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_off_stream_still_finishes_into_the_folder() {
        let d = tempfile::tempdir().unwrap();
        let stream = d.path().join("Recording-0001.aac");
        // A stream that ends abruptly, as after a crash: no clean stop.
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=f=440:r=48000:d=2", "-c:a", "aac", "-f", "adts"])
            .arg(&stream)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let bytes = std::fs::read(&stream).unwrap();
        std::fs::write(&stream, &bytes[..bytes.len() * 2 / 3]).unwrap();
        std::fs::write(stream.with_extension("json"), r#"{"title":"Recording-0001","started":1}"#).unwrap();
        let dest = d.path().join("Recordings");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("Recording-0001.m4a"), "taken").unwrap();
        let saved = finish(&stream, "Recording-0001", &dest).unwrap();
        assert_eq!(saved, dest.join("Recording-0001 2.m4a"));
        assert!(std::fs::metadata(&saved).unwrap().len() > 1000);
        assert!(!stream.exists() && !stream.with_extension("json").exists());
    }
}
