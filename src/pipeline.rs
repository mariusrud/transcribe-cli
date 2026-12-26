//! The work behind Enter: ffmpeg makes a 16 kHz mono WAV, then Parakeet (parakeet-mlx, the words)
//! and Nemotron 3 Diarization (nemo-speech, the speakers) run side by side, and their outputs are
//! merged into speaker turns. Everything runs locally; the audio never leaves the Mac.
//!
//! The tools give no machine-readable progress, so each bar is an estimate from the audio length
//! and the speed learned on earlier runs (`Config::learn`); it holds at 99% if a run goes long.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{Config, home};

pub const ASR_MODEL: &str = "mlx-community/parakeet-tdt-0.6b-v3";

#[derive(Clone, Default)]
pub struct Stage {
    pub started: Option<Instant>,
    pub estimate: f64,
    pub took: Option<Duration>,
}

impl Stage {
    /// Fraction done and seconds left, from the estimate.
    pub fn progress(&self) -> (f64, Option<f64>) {
        match (self.started, self.took) {
            (_, Some(_)) => (1.0, Some(0.0)),
            (None, _) => (0.0, None),
            (Some(t), None) => {
                let el = t.elapsed().as_secs_f64();
                ((el / self.estimate).min(0.99), (self.estimate > el).then_some(self.estimate - el))
            }
        }
    }
}

#[derive(Clone, Default)]
pub struct Progress {
    pub duration: f64,
    pub prepared: bool,
    pub asr: Stage,
    pub diar: Stage,
}

#[derive(Serialize, Deserialize)]
pub struct Turn {
    pub speaker: usize,
    pub start: f64,
    pub text: String,
}

#[derive(Serialize, Deserialize)]
pub struct Transcript {
    #[serde(skip)]
    pub source: PathBuf,
    /// The Voice Memos title, when it came from there; otherwise the file name stands in.
    #[serde(skip)]
    pub title: Option<String>,
    pub duration: f64,
    pub speakers: usize,
    /// On a call recording, the speaker who is the person at this Mac.
    pub you: Option<usize>,
    pub turns: Vec<Turn>,
}

/// The raw speaker id that stands for "you" on a call recording.
const YOU: usize = usize::MAX;

pub struct Job {
    pub progress: Arc<Mutex<Progress>>,
    pub result: Receiver<Result<Transcript>>,
    cancel: Arc<AtomicBool>,
}

impl Job {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// A tool from PATH, else the usual install places (a GUI-less launch can have a thin PATH).
pub fn tool(name: &str) -> PathBuf {
    let mut dirs: Vec<PathBuf> =
        std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs.extend([home().join(".local/bin"), "/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file()).unwrap_or_else(|| name.into())
}

/// The diarization weights already in the Hugging Face cache, so nemo-speech never downloads.
fn diar_model() -> Option<PathBuf> {
    let snaps = home().join(".cache/huggingface/hub/models--nvidia--Nemotron-3-Diarization/snapshots");
    std::fs::read_dir(snaps)
        .ok()?
        .flatten()
        .map(|e| e.path().join("Nemotron-3-Diarization.q8_0.gguf"))
        .find(|p| p.is_file())
}

/// Runs a command to the end, killing it if the job is cancelled. Its output goes to `log`, so a
/// chatty tool cannot fill a pipe and stall; the log's tail is the error on failure.
fn run(mut cmd: Command, log: &Path, cancel: &AtomicBool) -> Result<()> {
    let name = cmd.get_program().to_string_lossy().rsplit('/').next().unwrap_or("").to_string();
    let f = std::fs::File::create(log)?;
    let mut child: Child = cmd
        .stdin(Stdio::null())
        .stdout(f.try_clone()?)
        .stderr(f)
        .spawn()
        .with_context(|| format!("could not start {name}"))?;
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("cancelled");
        }
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(());
            }
            let out = std::fs::read_to_string(log).unwrap_or_default();
            let tail: Vec<&str> = out.lines().filter(|l| !l.trim().is_empty()).rev().take(3).collect();
            bail!("{name} failed: {}", tail.into_iter().rev().collect::<Vec<_>>().join(" / "));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// iCloud keeps an evicted file as a hidden `.<name>.icloud` placeholder; ask for it back and
/// wait until the real file is there.
pub fn placeholder(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_string_lossy();
    let p = path.with_file_name(format!(".{name}.icloud"));
    p.exists().then_some(p)
}

fn download(input: &Path, cancel: &AtomicBool) -> Result<()> {
    if input.is_file() || placeholder(input).is_none() {
        return Ok(());
    }
    let _ = Command::new("/usr/bin/brctl").arg("download").arg(input).output();
    let deadline = Instant::now() + Duration::from_secs(1800);
    while !input.is_file() {
        if cancel.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        if Instant::now() > deadline {
            bail!("iCloud did not download {} in time", input.display());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

fn duration_of(input: &Path) -> Result<f64> {
    let out = Command::new(tool("ffprobe"))
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
        .arg(input)
        .output()
        .context("could not run ffprobe")?;
    String::from_utf8_lossy(&out.stdout).trim().parse().map_err(|_| anyhow!("not an audio file ffmpeg can read"))
}

pub fn start(input: PathBuf, cfg: Config) -> Job {
    let progress = Arc::new(Mutex::new(Progress::default()));
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = channel();
    let (p, c) = (progress.clone(), cancel.clone());
    std::thread::spawn(move || {
        let stamp =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let tmp = std::env::temp_dir().join(format!("transcribe-{}-{stamp}", std::process::id()));
        let result = work(&input, &cfg, &tmp, &p, &c);
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = tx.send(result);
    });
    Job { progress, result: rx, cancel }
}

fn work(
    input: &Path,
    cfg: &Config,
    tmp: &Path,
    p: &Arc<Mutex<Progress>>,
    cancel: &Arc<AtomicBool>,
) -> Result<Transcript> {
    std::fs::create_dir_all(tmp)?;
    download(input, cancel)?;
    let duration = duration_of(input)?;
    p.lock().unwrap().duration = duration;
    let wav = tmp.join("audio.wav");
    let mut ff = Command::new(tool("ffmpeg"));
    ff.args(["-v", "error", "-y", "-i"]).arg(input).args(["-ac", "1", "-ar", "16000"]).arg(&wav);
    run(ff, &tmp.join("ffmpeg.log"), cancel)?;

    {
        let mut g = p.lock().unwrap();
        g.prepared = true;
        let now = Some(Instant::now());
        g.asr = Stage { started: now, estimate: (cfg.asr_overhead + duration * cfg.asr_rtf).max(2.0), took: None };
        g.diar = Stage { started: now, estimate: (cfg.diar_overhead + duration * cfg.diar_rtf).max(2.0), took: None };
    }

    let asr = {
        let (wav, tmp, cancel, p) = (wav.clone(), tmp.to_path_buf(), cancel.clone(), p.clone());
        let mut cmd = Command::new(tool("parakeet-mlx"));
        cmd.args(["--model", ASR_MODEL, "--output-format", "json", "--output-dir"]).arg(&tmp).arg(&wav);
        std::thread::spawn(move || -> Result<Value> {
            run(cmd, &tmp.join("parakeet.log"), &cancel)?;
            mark_done(&mut p.lock().unwrap().asr);
            Ok(serde_json::from_str(&std::fs::read_to_string(tmp.join("audio.json"))?)?)
        })
    };
    let diar_out = tmp.join("diar.json");
    let mut cmd = Command::new(tool("nemo-speech"));
    cmd.arg("diarize").arg(&wav);
    if let Some(m) = diar_model() {
        cmd.arg("-m").arg(m);
    }
    cmd.args(["--device", "metal", "--preset", "v3-streaming", "--format", "json", "--force", "--quiet", "-o"])
        .arg(&diar_out);

    let diar = run(cmd, &tmp.join("diar.log"), cancel)
        .and_then(|_| Ok(serde_json::from_str::<Value>(&std::fs::read_to_string(&diar_out)?)?));
    if diar.is_ok() {
        mark_done(&mut p.lock().unwrap().diar);
    } else {
        cancel.store(true, Ordering::Relaxed);
    }
    let words = asr.join().map_err(|_| anyhow!("parakeet thread panicked"))??;
    let mut segs = segments(&diar?);
    if is_call(input) {
        let energy = channel_energy(input, tmp, cancel)?;
        let you = you_speakers(&energy, &segs);
        for s in segs.iter_mut().filter(|s| you.contains(&s.speaker)) {
            s.speaker = YOU;
        }
    }
    Ok(merge(input, duration, &parakeet_words(&words), &segs))
}

/// Each stage marks itself done the moment it finishes, so its bar fills on time.
fn mark_done(s: &mut Stage) {
    s.took = s.started.map(|t| t.elapsed());
}

pub struct Word {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub speaker: usize,
}

/// Parakeet's sub-word tokens joined into words: a token that starts with a space starts a word.
pub fn parakeet_words(j: &Value) -> Vec<Word> {
    let mut out: Vec<Word> = Vec::new();
    for s in j["sentences"].as_array().into_iter().flatten() {
        for t in s["tokens"].as_array().into_iter().flatten() {
            let text = t["text"].as_str().unwrap_or("");
            let (start, end) = (t["start"].as_f64().unwrap_or(0.0), t["end"].as_f64().unwrap_or(0.0));
            match out.last_mut() {
                Some(w) if !text.starts_with(' ') => {
                    w.text.push_str(text);
                    w.end = end;
                }
                _ => out.push(Word { text: text.trim().to_string(), start, end }),
            }
        }
    }
    out.retain(|w| !w.text.is_empty());
    out
}

pub fn segments(j: &Value) -> Vec<Segment> {
    j["segments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| Segment {
            start: s["start"].as_f64().unwrap_or(0.0),
            end: s["end"].as_f64().unwrap_or(0.0),
            speaker: s["speaker"].as_u64().unwrap_or(0) as usize,
        })
        .collect()
}

/// Each word goes to the speaker whose segment overlaps it most (else the nearest one); runs of
/// one speaker with gaps under two seconds make a turn. Speakers are numbered 1, 2, … in the
/// order they first speak.
pub fn merge(source: &Path, duration: f64, words: &[Word], segs: &[Segment]) -> Transcript {
    let speaker_of = |w: &Word| -> usize {
        let best = segs
            .iter()
            .map(|s| (s.speaker, w.end.min(s.end) - w.start.max(s.start)))
            .filter(|(_, o)| *o > 0.0)
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((sp, _)) = best {
            return sp;
        }
        let mid = (w.start + w.end) / 2.0;
        let dist = |s: &Segment| (mid - s.start).abs().min((mid - s.end).abs());
        segs.iter().min_by(|a, b| dist(a).total_cmp(&dist(b))).map(|s| s.speaker).unwrap_or(0)
    };
    let mut order: Vec<usize> = Vec::new();
    let mut turns: Vec<Turn> = Vec::new();
    let mut last_end = f64::MIN;
    for w in words {
        let raw = speaker_of(w);
        let speaker = match order.iter().position(|s| *s == raw) {
            Some(i) => i + 1,
            None => {
                order.push(raw);
                order.len()
            }
        };
        match turns.last_mut() {
            Some(t) if t.speaker == speaker && w.start - last_end < 2.0 => {
                t.text.push(' ');
                t.text.push_str(&w.text);
            }
            _ => turns.push(Turn { speaker, start: w.start, text: w.text.clone() }),
        }
        last_end = w.end;
    }
    let you = order.iter().position(|s| *s == YOU).map(|i| i + 1);
    Transcript { source: source.to_path_buf(), title: None, duration, speakers: order.len(), you, turns }
}

/// `m:ss`, or `h:mm:ss` past an hour.
pub fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// A recording this app made with the computer's sound (mic left, computer right).
fn is_call(input: &Path) -> bool {
    Command::new(tool("ffprobe"))
        .args(["-v", "error", "-show_entries", "format_tags=comment", "-of", "default=nw=1:nk=1"])
        .arg(input)
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == crate::recorder::CALL_TAG)
}

/// Mean square of the left (mic) and right (computer) channels, per tenth of a second.
fn channel_energy(input: &Path, tmp: &Path, cancel: &Arc<AtomicBool>) -> Result<Vec<(f64, f64)>> {
    let raw = tmp.join("channels.raw");
    let mut ff = Command::new(tool("ffmpeg"));
    ff.args(["-v", "error", "-y", "-i"]).arg(input).args(["-ac", "2", "-ar", "8000", "-f", "s16le"]).arg(&raw);
    run(ff, &tmp.join("channels.log"), cancel)?;
    let bytes = std::fs::read(&raw)?;
    let _ = std::fs::remove_file(&raw);
    Ok(energy_windows(&bytes, 800))
}

/// Interleaved stereo s16le into per-window mean squares; `frames` per window.
fn energy_windows(bytes: &[u8], frames: usize) -> Vec<(f64, f64)> {
    bytes
        .chunks(frames * 4)
        .map(|w| {
            let (mut l, mut r, mut n) = (0.0f64, 0.0f64, 0.0f64);
            for f in w.as_chunks::<4>().0 {
                let a = i16::from_le_bytes([f[0], f[1]]) as f64 / 32768.0;
                let b = i16::from_le_bytes([f[2], f[3]]) as f64 / 32768.0;
                l += a * a;
                r += b * b;
                n += 1.0;
            }
            (l / n.max(1.0), r / n.max(1.0))
        })
        .collect()
}

/// The diarized speakers who are the person at this Mac: much louder on the microphone than on
/// the computer's sound, which carries only the far end of the call.
fn you_speakers(energy: &[(f64, f64)], segs: &[Segment]) -> Vec<usize> {
    let mut sums: std::collections::BTreeMap<usize, (f64, f64)> = Default::default();
    for s in segs {
        let (a, b) = ((s.start * 10.0) as usize, ((s.end * 10.0).ceil() as usize).min(energy.len()));
        let e = sums.entry(s.speaker).or_default();
        for (l, r) in energy.get(a..b).unwrap_or(&[]) {
            e.0 += l;
            e.1 += r;
        }
    }
    sums.into_iter().filter(|(_, (l, r))| 10.0 * ((l + 1e-12) / (r + 1e-12)).log10() > 6.0).map(|(s, _)| s).collect()
}

/// The metadata key that holds an attached transcript, as JSON, inside an `.m4a`.
const ATTACHED: &str = "transcribe_transcript";

/// Writes the transcript into the recording itself, as Voice Memos does with its own: a
/// metadata entry, the audio copied untouched. A temporary file beside it, then a rename, so the
/// recording is never half-written.
pub fn attach(t: &Transcript) -> Result<()> {
    let src = &t.source;
    let name = src.file_name().ok_or_else(|| anyhow!("not a file"))?.to_string_lossy().to_string();
    let tmp = src.with_file_name(format!(".{name}.attach.m4a"));
    let out = Command::new(tool("ffmpeg"))
        .args(["-v", "error", "-y", "-i"])
        .arg(src)
        .args(["-map", "0", "-map_metadata", "0", "-c", "copy", "-movflags", "+faststart+use_metadata_tags"])
        .args(["-metadata", &format!("{ATTACHED}={}", serde_json::to_string(t)?)])
        .arg(&tmp)
        .output()
        .context("could not run ffmpeg")?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp);
        bail!("could not attach the transcript: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    // Keep the recording's date: the list orders by it and `latest` means the newest recording.
    if let Ok(when) = std::fs::metadata(src).and_then(|m| m.modified()) {
        let _ = std::fs::File::options().write(true).open(&tmp).and_then(|f| f.set_modified(when));
    }
    std::fs::rename(&tmp, src)?;
    Ok(())
}

/// The transcript attached to a recording, if it has one.
pub fn attached(path: &Path) -> Option<Transcript> {
    let out = Command::new(tool("ffprobe"))
        .args(["-v", "error", "-show_entries", &format!("format_tags={ATTACHED}"), "-of", "json"])
        .arg(path)
        .output()
        .ok()?;
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    let mut t: Transcript = serde_json::from_str(v["format"]["tags"][ATTACHED].as_str()?).ok()?;
    t.source = path.to_path_buf();
    Some(t)
}

/// A cheap check for the list: reads only the file's `moov` box (its index and metadata), where
/// `attach` puts the transcript, not the audio.
pub fn has_attached(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut at = 0u64;
    while at + 8 <= len {
        let mut head = [0u8; 16];
        if f.seek(SeekFrom::Start(at)).is_err() || f.read_exact(&mut head[..8]).is_err() {
            return false;
        }
        let mut size = u32::from_be_bytes(head[..4].try_into().unwrap()) as u64;
        let mut body = 8;
        if size == 1 {
            if f.read_exact(&mut head[8..16]).is_err() {
                return false;
            }
            size = u64::from_be_bytes(head[8..16].try_into().unwrap());
            body = 16;
        } else if size == 0 {
            size = len - at;
        }
        if &head[4..8] == b"moov" {
            let mut buf = Vec::new();
            return f.take(size.saturating_sub(body).min(64 << 20)).read_to_end(&mut buf).is_ok()
                && buf.windows(ATTACHED.len()).any(|w| w == ATTACHED.as_bytes());
        }
        if size < 8 {
            return false;
        }
        at += size;
    }
    false
}

impl Transcript {
    /// "You" for the person at this Mac on a call; the others "Speaker 1", "Speaker 2", ….
    pub fn label(&self, speaker: usize) -> String {
        match self.you {
            Some(y) if y == speaker => "You".into(),
            Some(y) if y < speaker => format!("Speaker {}", speaker - 1),
            _ => format!("Speaker {speaker}"),
        }
    }

    /// What the recording is called: its Voice Memos title, else its file name.
    pub fn name(&self) -> String {
        self.title
            .clone()
            .unwrap_or_else(|| self.source.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())
    }

    pub fn markdown(&self, title: &str) -> String {
        let mut out = format!(
            "# {title}\n\n{} · {} · {} speaker{}\n\n",
            self.name(),
            clock(self.duration),
            self.speakers,
            if self.speakers == 1 { "" } else { "s" }
        );
        for t in &self.turns {
            out.push_str(&format!("**{}** · {}\n{}\n\n", self.label(t.speaker), clock(t.start), t.text));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_join_into_words() {
        let j = serde_json::json!({"sentences": [{"tokens": [
            {"text": " Hel", "start": 0.0, "end": 0.1}, {"text": "lo", "start": 0.1, "end": 0.2},
            {"text": ",", "start": 0.2, "end": 0.2}, {"text": " there", "start": 0.3, "end": 0.5}]}]});
        let w = parakeet_words(&j);
        assert_eq!(w.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Hello,", "there"]);
        assert_eq!(w[0].end, 0.2);
    }

    #[test]
    fn the_speaker_loud_on_the_mic_is_you() {
        // Speaker 1 talks into the mic (left); speaker 2 comes from the call (right), with a
        // little room bleed into the mic.
        let mut bytes = Vec::new();
        for i in 0..16000 {
            let (l, r) = if i < 8000 { (8000i16, 0i16) } else { (500, 8000) };
            bytes.extend(l.to_le_bytes());
            bytes.extend(r.to_le_bytes());
        }
        let e = energy_windows(&bytes, 800);
        let segs = [Segment { start: 0.0, end: 1.0, speaker: 1 }, Segment { start: 1.0, end: 2.0, speaker: 2 }];
        assert_eq!(you_speakers(&e, &segs), vec![1]);
    }

    #[test]
    fn you_keeps_the_other_speakers_numbered_from_one() {
        let t =
            Transcript { source: PathBuf::new(), title: None, duration: 0.0, speakers: 3, you: Some(2), turns: vec![] };
        assert_eq!([t.label(1), t.label(2), t.label(3)], ["Speaker 1", "You", "Speaker 2"]);
    }

    #[test]
    fn words_go_to_speakers_numbered_by_first_arrival() {
        let w = |t: &str, s: f64| Word { text: t.into(), start: s, end: s + 0.4 };
        let words = [w("hi", 0.0), w("there", 0.5), w("yo", 3.0), w("back", 6.0)];
        let segs = [
            Segment { start: 0.0, end: 1.0, speaker: 5 },
            Segment { start: 2.9, end: 3.5, speaker: 2 },
            Segment { start: 5.9, end: 7.0, speaker: 5 },
        ];
        let t = merge(Path::new("a.m4a"), 7.0, &words, &segs);
        assert_eq!(t.speakers, 2);
        let got: Vec<(usize, &str)> = t.turns.iter().map(|t| (t.speaker, t.text.as_str())).collect();
        assert_eq!(got, [(1, "hi there"), (2, "yo"), (1, "back")]);
    }

    #[test]
    fn clock_formats() {
        assert_eq!(clock(65.0), "1:05");
        assert_eq!(clock(3725.0), "1:02:05");
    }
}

#[cfg(test)]
mod attach_tests {
    use super::*;

    #[test]
    fn a_transcript_rides_inside_the_recording() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("Recording-0001.m4a");
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=d=2", "-c:a", "aac"])
            .arg(&f)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        assert!(!has_attached(&f));
        let t = Transcript {
            source: f.clone(),
            title: None,
            duration: 2.0,
            speakers: 2,
            you: Some(1),
            turns: vec![Turn { speaker: 1, start: 0.5, text: "Hello, \"quoted\" = fine".into() }],
        };
        attach(&t).unwrap();
        assert!(has_attached(&f));
        let back = attached(&f).unwrap();
        assert_eq!((back.speakers, back.you, back.turns[0].text.as_str()), (2, Some(1), "Hello, \"quoted\" = fine"));
        assert!((duration_of(&f).unwrap() - 2.0).abs() < 0.1);
        // The recording keeps its date.
        let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(old).unwrap();
        attach(&t).unwrap();
        assert_eq!(std::fs::metadata(&f).unwrap().modified().unwrap(), old);
        // Only the recording remains: no temporary file left beside it.
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }
}
