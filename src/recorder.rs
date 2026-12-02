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
//! With computer audio on (a video call), a helper (`tap/tap.swift`, embedded at build time)
//! captures everything the Mac plays through a Core Audio process tap, and ffmpeg records a stereo
//! file: the microphone on the left, the computer on the right. The file is tagged
//! ([`CALL_TAG`]) so transcription can tell which speaker is the person at this Mac. macOS asks
//! once, for the terminal app, under Privacy & Security › Screen & System Audio Recording; refused,
//! the tap delivers silence rather than an error.
//!
//! The level meter reads ffmpeg's own RMS measurement, printed every few hundredths of a second.
//! Long silence is called out because a docked Mac with its lid shut records zeros from the
//! built-in microphone without any error (the author's notes).

use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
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

/// The `comment` tag on a recording with the microphone left and the computer's sound right.
pub const CALL_TAG: &str = "transcribe: left microphone, right computer audio";

#[derive(Default)]
pub struct Level {
    /// Latest microphone RMS in dBFS; `None` until the first reading.
    pub db: Option<f64>,
    pub silent_since: Option<Instant>,
    /// The same for the computer's sound, when it is recorded.
    pub sys_db: Option<f64>,
    pub sys_silent_since: Option<Instant>,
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
    #[serde(default)]
    call: bool,
}

pub struct Recording {
    pub title: String,
    pub device: String,
    pub started: Instant,
    pub level: Arc<Mutex<Level>>,
    pub stream: PathBuf,
    /// Recording the computer's sound too.
    pub call: bool,
    child: Child,
    stdin: Option<ChildStdin>,
    tap: Option<Child>,
    /// The live transcript, when it could start.
    pub live: Option<crate::live::Live>,
}

/// The embedded system-audio helper, written out beside the state on first use.
static TAP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/transcribe-tap"));

fn tap_path() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("TRANSCRIBE_TAP") {
        return Ok(PathBuf::from(p));
    }
    if TAP.is_empty() {
        bail!("this build has no computer-audio helper (Xcode command-line tools were missing)");
    }
    let path = state_dir().with_file_name("bin").join("transcribe-tap");
    if std::fs::metadata(&path).map(|m| m.len()).ok() != Some(TAP.len() as u64) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("new");
        std::fs::write(&tmp, TAP)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(path)
}

/// Starts the helper; returns it, the read end of its audio pipe, and its sample rate and channels.
fn start_tap() -> Result<(Child, OwnedFd, u32, u32)> {
    let mut fds = [0; 2];
    // SAFETY: a fresh pipe, both ends owned below and closed on exec unless handed on.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            bail!("could not make a pipe");
        }
        for fd in fds {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    let mut tap = Command::new(tap_path()?)
        .stdin(Stdio::null())
        .stdout(Stdio::from(write))
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .context("could not start the computer-audio helper")?;
    let (tx, rx) = std::sync::mpsc::channel();
    let err = tap.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(err).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let first = rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default();
    let mut f = first.split_whitespace();
    match (f.next(), f.next().and_then(|r| r.parse().ok()), f.next().and_then(|c| c.parse().ok())) {
        (Some("FORMAT"), Some(rate), Some(ch)) => Ok((tap, read, rate, ch)),
        _ => {
            let _ = tap.kill();
            let _ = tap.wait();
            let why = first.trim_start_matches("ERROR ").to_string();
            bail!(
                "could not capture computer audio: {}",
                if why.is_empty() { "the helper did not start" } else { &why }
            )
        }
    }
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
    pub fn start(title: &str, dest: &Path, call: bool) -> Result<Recording> {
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
            // By ":default", never by name: ffmpeg reads a name starting with a digit ("4K SlimFit Cam") as an index.
            Err(_) => vec!["-f".into(), "avfoundation".into(), "-i".into(), ":default".into()],
        };
        const METER: &str = "asetnsamples=n=2400,astats=metadata=1:reset=1";
        let mut cmd = Command::new(crate::pipeline::tool("ffmpeg"));
        cmd.args(["-hide_banner", "-nostats", "-y"]).args(&input);
        let mut tap = None;
        if call {
            let (child, read, rate, ch) = start_tap()?;
            let fd = read.as_raw_fd();
            // The helper's audio arrives on ffmpeg's descriptor 3.
            // SAFETY: dup2 is async-signal-safe; the copy on 3 survives exec.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::dup2(fd, 3) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            cmd.args(["-f", "f32le", "-ar", &rate.to_string(), "-ac", &ch.to_string(), "-i", "pipe:3"]);
            let sys = if ch >= 2 { "0.5*c0+0.5*c1" } else { "c0" };
            cmd.args([
                "-filter_complex",
                &format!(
                    "[0:a]pan=mono|c0=c0,aresample=48000[m];[1:a]pan=mono|c0={sys},aresample=48000[s];\
                     [m][s]join=inputs=2:channel_layout=stereo,{METER},\
                     ametadata=mode=print:key=lavfi.astats.1.RMS_level,ametadata=mode=print:key=lavfi.astats.2.RMS_level[out]"
                ),
                "-map",
                "[out]",
                "-c:a",
                "aac",
                "-b:a",
                "96k",
            ]);
            // Kept open until ffmpeg has its copy; dropped (closed) here after spawn.
            tap = Some((child, read));
        } else {
            cmd.args([
                "-af",
                &format!("{METER},ametadata=mode=print:key=lavfi.astats.Overall.RMS_level"),
                "-ac",
                "1",
                "-c:a",
                "aac",
                "-b:a",
                "64k",
            ]);
        }
        let spawned = cmd
            .args([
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
            .context("could not start ffmpeg");
        let tap = tap.map(|(child, _read)| child);
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                if let Some(mut t) = tap {
                    let _ = t.kill();
                    let _ = t.wait();
                }
                return Err(e);
            }
        };
        let app = std::process::id() as i32;
        std::fs::write(
            stream.with_extension("json"),
            serde_json::to_string(&Sidecar { title: title.into(), started: unix_now(), pid: app, call })?,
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
                    Some((k, v)) => {
                        let db = v.trim().parse::<f64>().unwrap_or(f64::NEG_INFINITY);
                        let g = &mut *g;
                        // Channel 2 is the computer's sound; anything else is the microphone.
                        let (level, since) = if k.ends_with("astats.2.") {
                            (&mut g.sys_db, &mut g.sys_silent_since)
                        } else {
                            (&mut g.db, &mut g.silent_since)
                        };
                        *level = Some(db);
                        if db < SILENCE_DB {
                            since.get_or_insert_with(Instant::now);
                        } else {
                            *since = None;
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
        // `TRANSCRIBE_LIVE=0` records without the live transcript (tests).
        let live =
            (std::env::var("TRANSCRIBE_LIVE").as_deref() != Ok("0")).then(|| crate::live::Live::start(&stream, call));
        Ok(Recording {
            title: title.into(),
            device,
            started: Instant::now(),
            level,
            stream,
            call,
            child,
            stdin,
            tap,
            live,
        })
    }

    /// ffmpeg exited on its own: the microphone could not be opened, or was refused.
    pub fn failed(&mut self) -> Option<String> {
        match self.child.try_wait() {
            Ok(Some(_)) => {
                self.end_tap();
                self.live = None;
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
        // With two inputs ffmpeg ignores `q`; SIGINT is its other clean stop.
        // SAFETY: a plain signal to our own child.
        unsafe { libc::kill(self.child.id() as i32, libc::SIGINT) };
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.child.try_wait()?.is_none() {
            if Instant::now() > deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        self.end_tap();
        if let Some(l) = self.live.take() {
            l.finish();
        }
        finish(&self.stream, &self.title, dest)
    }

    /// The helper stops by itself once ffmpeg stops reading; this makes sure.
    fn end_tap(&mut self) {
        if let Some(mut t) = self.tap.take() {
            // SAFETY: a plain signal to our own child.
            unsafe { libc::kill(t.id() as i32, libc::SIGINT) };
            let deadline = Instant::now() + Duration::from_secs(2);
            while matches!(t.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = t.kill();
            let _ = t.wait();
        }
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
            // And the live transcript's server, which would otherwise outlive the app.
            if let Some(pid) = std::fs::read_to_string(Path::new(stream).with_extension("live.pid"))
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
            {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            let _ = finish(Path::new(stream), title, Path::new(dest));
            return;
        }
    }
}

/// Recordings in progress now, in any copy of the app: title, start (Unix seconds), stream.
pub fn live() -> Vec<(String, i64, PathBuf)> {
    std::fs::read_dir(state_dir())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| {
            let s: Sidecar = serde_json::from_str(&std::fs::read_to_string(&p).ok()?).ok()?;
            (s.pid > 0 && alive(s.pid)).then(|| (s.title, s.started, p.with_extension("aac")))
        })
        .collect()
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
    let call = std::fs::read_to_string(stream.with_extension("json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Sidecar>(&s).ok())
        .is_some_and(|s| s.call);
    let mut ff = Command::new(crate::pipeline::tool("ffmpeg"));
    ff.args(["-v", "error", "-y", "-i"]).arg(stream).args(["-c", "copy", "-movflags", "+faststart"]);
    if call {
        ff.args(["-metadata", &format!("comment={CALL_TAG}")]);
    }
    let out = ff.arg(&staged).output().context("could not run ffmpeg")?;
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
    // The live draft: the full transcription replaces it.
    for ext in ["live.md", "live.log", "live.pid"] {
        let _ = std::fs::remove_file(stream.with_extension(ext));
    }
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
