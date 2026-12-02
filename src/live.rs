//! Live transcription while recording, so a long meeting has words before it ends.
//!
//! Nemotron Speech Streaming (`nemotron-en`) runs in a local `nemo-speech serve`, spoken to over
//! its OpenAI-style realtime WebSocket. The audio does not come from the recording's ffmpeg: a
//! reader follows the recording's stream file as it grows and decodes it with a second ffmpeg,
//! so nothing here can stall or end the recording. On a call recording the microphone and the
//! computer's sound go to separate sessions, so each line is "You" or "Them" as it arrives.
//!
//! Finished lines are appended to a `.live.md` beside the stream (`ts live` prints it, for
//! agents following a meeting). When the recording stops, the full transcription replaces this
//! draft. Live speaker labels for a room are not attempted: the streaming diarizer put 59 of 75
//! minutes of a three-person meeting on one speaker.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

use crate::config::home;
use crate::pipeline::{clock, tool};

const MODEL: &str = "nemotron-en";
const RATE: usize = 16_000;

/// What the screen shows: finished lines, the line being heard, and any trouble.
#[derive(Default)]
pub struct Text {
    pub lines: Vec<String>,
    pub partial: String,
    pub status: String,
    pub error: Option<String>,
}

pub struct Live {
    pub text: Arc<Mutex<Text>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    server: Arc<Mutex<Option<Child>>>,
}

/// The live transcript beside a recording's stream.
pub fn file_for(stream: &Path) -> PathBuf {
    stream.with_extension("live.md")
}

/// Whether the streaming model is on this Mac; `nemo-speech serve` would otherwise download it.
fn model_present() -> bool {
    std::fs::read_dir(home().join("Library/Caches/NeMoSpeech/models/nvidia/nemotron-speech-streaming-en-0.6b"))
        .map(|mut d| d.next().is_some())
        .unwrap_or(false)
}

impl Live {
    /// Starts following `stream` (ADTS AAC, growing). `call`: stereo, mic left, computer right.
    pub fn start(stream: &Path, call: bool) -> Live {
        let text = Arc::new(Mutex::new(Text { status: "starting live transcript…".into(), ..Default::default() }));
        let stop = Arc::new(AtomicBool::new(false));
        let server = Arc::new(Mutex::new(None));
        let file = file_for(stream);
        let _ = std::fs::write(&file, "");
        let (t, s, srv, st, f) = (text.clone(), stop.clone(), server.clone(), stream.to_path_buf(), file.clone());
        let worker = std::thread::spawn(move || {
            if let Err(e) = run(&st, call, &f, &t, &s, &srv) {
                let mut g = t.lock().unwrap();
                g.error = Some(format!("live transcript off: {e}"));
                g.status.clear();
            }
        });
        Live { text, stop, worker: Some(worker), server }
    }

    /// Lets the last words through (up to a few seconds), then shuts everything down.
    pub fn finish(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(w) = self.worker.take() {
            let deadline = Instant::now() + Duration::from_secs(4);
            while !w.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(mut c) = self.server.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn run(
    stream: &Path,
    call: bool,
    file: &Path,
    text: &Arc<Mutex<Text>>,
    stop: &Arc<AtomicBool>,
    server: &Arc<Mutex<Option<Child>>>,
) -> Result<()> {
    if !model_present() {
        bail!("the streaming model is missing (nemo-speech pull {MODEL})");
    }
    // A free local port for this recording's server.
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let log = std::fs::File::create(stream.with_extension("live.log"))?;
    let child = Command::new(tool("nemo-speech"))
        .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string(), "--asr-model", MODEL])
        .args(["--device", "metal", "--no-ui", "--quiet"])
        // Endpointing is off on the server by default, whatever a session asks for.
        .args(["--asr.endpointing.enable=true", "--asr.endpointing.stop_history_eou_ms=700"])
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()
        .context("could not start nemo-speech")?;
    // The watchdog ends the server from this file if the app dies.
    let _ = std::fs::write(stream.with_extension("live.pid"), child.id().to_string());
    *server.lock().unwrap() = Some(child);
    wait_ready(port, stop)?;
    text.lock().unwrap().status.clear();

    // One session per channel: the room, or You and Them on a call.
    let labels: Vec<&str> = if call { vec!["You", "Them"] } else { vec![""] };
    let started = Instant::now();
    let out = Arc::new(Mutex::new(std::fs::OpenOptions::new().append(true).open(file)?));
    let mut feeds: Vec<Sender<Vec<u8>>> = Vec::new();
    let mut sessions = Vec::new();
    for (i, label) in labels.iter().enumerate() {
        let (tx, rx) = channel();
        feeds.push(tx);
        let (label, text, out) = (label.to_string(), text.clone(), out.clone());
        sessions.push(std::thread::spawn(move || {
            if let Err(e) = session(port, i, &label, rx, &text, &out, started) {
                text.lock().unwrap().error = Some(format!("live transcript stopped: {e}"));
            }
        }));
    }
    decode(stream, labels.len(), stop, &feeds)?;
    drop(feeds);
    for s in sessions {
        let _ = s.join();
    }
    Ok(())
}

/// Waits for the server to answer (it loads the model first).
fn wait_ready(port: u16, stop: &Arc<AtomicBool>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(90);
    while Instant::now() < deadline {
        if stop.load(Ordering::Relaxed) {
            bail!("stopped");
        }
        if let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = s.write_all(b"GET /v1/models HTTP/1.0\r\n\r\n");
            let mut buf = [0u8; 12];
            if s.read_exact(&mut buf).is_ok() && buf.starts_with(b"HTTP/1.") && &buf[9..12] == b"200" {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    bail!("nemo-speech did not start")
}

/// Follows the growing stream into an ffmpeg decoder and hands 16 kHz PCM, one channel per
/// session, to the sessions. Ends once the recording has stopped and every byte is through.
fn decode(stream: &Path, channels: usize, stop: &Arc<AtomicBool>, feeds: &[Sender<Vec<u8>>]) -> Result<()> {
    let mut dec = Command::new(tool("ffmpeg"))
        .args(["-v", "error", "-f", "aac", "-i", "pipe:0", "-ac", &channels.to_string(), "-ar", &RATE.to_string()])
        .args(["-f", "s16le", "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("could not start the live decoder")?;
    let mut input = dec.stdin.take().unwrap();
    let mut output = dec.stdout.take().unwrap();
    let (src, stop) = (stream.to_path_buf(), stop.clone());
    let tail = std::thread::spawn(move || -> Result<()> {
        let mut f = std::fs::File::open(&src)?;
        let mut buf = vec![0u8; 16 << 10];
        loop {
            let n = f.read(&mut buf)?;
            if n > 0 {
                input.write_all(&buf[..n])?;
            } else if stop.load(Ordering::Relaxed) {
                // One more look: the recording may have written its last packets.
                let n = f.read(&mut buf)?;
                if n == 0 {
                    return Ok(());
                }
                input.write_all(&buf[..n])?;
            } else {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    });
    // 100 ms of frames at a time.
    let frame = 2 * channels;
    let mut buf = vec![0u8; RATE / 10 * frame];
    loop {
        let mut got = 0;
        while got < buf.len() {
            match output.read(&mut buf[got..])? {
                0 => break,
                n => got += n,
            }
        }
        if got == 0 {
            break;
        }
        let whole = got - got % frame;
        for (c, feed) in feeds.iter().enumerate() {
            let mono: Vec<u8> = buf[..whole].chunks_exact(frame).flat_map(|f| [f[2 * c], f[2 * c + 1]]).collect();
            let _ = feed.send(mono);
        }
        if got < buf.len() {
            break;
        }
    }
    let _ = tail.join();
    let _ = dec.wait();
    Ok(())
}

/// One realtime session: audio in, finished lines out to the screen and the live file.
fn session(
    port: u16,
    index: usize,
    label: &str,
    audio: Receiver<Vec<u8>>,
    text: &Arc<Mutex<Text>>,
    out: &Arc<Mutex<std::fs::File>>,
    started: Instant,
) -> Result<()> {
    let url = format!("ws://127.0.0.1:{port}/v1/audio/transcriptions/realtime");
    let (mut ws, _) = tungstenite::connect(&url).map_err(|e| anyhow!("could not connect: {e}"))?;
    if let tungstenite::stream::MaybeTlsStream::Plain(s) = ws.get_ref() {
        s.set_read_timeout(Some(Duration::from_millis(20)))?;
    }
    let setup = json!({"type": "session.update", "session": {
        "sample_rate": RATE, "language": "en", "automatic_punctuation": true, "word_timestamps": true,
        // Finish a line at each pause, so the live file grows during the meeting, not at the end.
        "endpointing": true, "endpointing_ms": 700}});
    ws.send(Message::text(setup.to_string()))?;
    let mut sent = 0usize;
    let mut done = false;
    loop {
        match audio.recv_timeout(Duration::from_millis(20)) {
            Ok(pcm) => {
                sent += pcm.len() / 2;
                ws.send(Message::binary(pcm))?;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) if !done => {
                ws.send(Message::text(json!({"type": "input_audio_buffer.commit"}).to_string()))?;
                done = true;
            }
            Err(RecvTimeoutError::Disconnected) => {}
        }
        if !read_events(&mut ws, index, label, text, out, sent, started)? {
            return Ok(());
        }
    }
}

/// Handles whatever the server has sent; false once the session is over.
fn read_events(
    ws: &mut WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>,
    index: usize,
    label: &str,
    text: &Arc<Mutex<Text>>,
    out: &Arc<Mutex<std::fs::File>>,
    sent: usize,
    started: Instant,
) -> Result<bool> {
    loop {
        let msg = match ws.read() {
            Ok(m) => m,
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
            {
                return Ok(true);
            }
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let Message::Text(body) = msg else {
            if matches!(msg, Message::Close(_)) {
                return Ok(false);
            }
            continue;
        };
        let m: Value = serde_json::from_str(&body).unwrap_or_default();
        let kind = m["type"].as_str().unwrap_or_default();
        if std::env::var_os("TRANSCRIBE_LIVE_DEBUG").is_some() && !kind.ends_with(".delta") {
            eprintln!("live event: {}", body.chars().take(400).collect::<String>());
        }
        let mut g = text.lock().unwrap();
        if kind.ends_with(".delta") {
            if index == 0 || g.partial.is_empty() {
                g.partial.push_str(m["delta"].as_str().unwrap_or_default());
            }
        } else if kind.ends_with(".completed") {
            let said = m["transcript"].as_str().unwrap_or_default().trim().to_string();
            g.partial.clear();
            if said.is_empty() {
                continue;
            }
            // When it was said: the first word's time, else how much audio had gone in.
            let at = m["words"][0]["start"].as_f64().unwrap_or(sent as f64 / RATE as f64);
            let line = if label.is_empty() {
                format!("[{}] {said}", clock(at))
            } else {
                format!("[{}] {label}: {said}", clock(at))
            };
            let _ = writeln!(out.lock().unwrap(), "{line}\n");
            g.lines.push(line);
        } else if kind == "input_audio_buffer.committed" {
            return Ok(false);
        } else if kind == "error" {
            g.error = Some(m["error"]["message"].as_str().unwrap_or("error").to_string());
        }
        let _ = started;
    }
}
