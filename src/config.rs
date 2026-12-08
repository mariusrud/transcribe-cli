//! Settings in `~/.config/transcribe/config.toml` (`TRANSCRIBE_CONFIG_DIR` overrides the folder),
//! the same place atlas-cli keeps its own. Besides the save folder, it keeps the speed each model
//! has shown on this Mac, so the progress bars' time estimates improve with use.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("TRANSCRIBE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| home().join(".config/transcribe"))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Where `s` saves transcripts.
    pub save_dir: PathBuf,
    /// Where finished recordings go, and the folder listed beside Voice Memos.
    pub recordings_dir: PathBuf,
    /// The last choice in the new-recording box: also record what the Mac plays (calls).
    pub computer_audio: bool,
    /// Seconds of work per second of audio, learned from past runs.
    pub asr_rtf: f64,
    pub diar_rtf: f64,
    /// Fixed start-up seconds (model load) before audio-length work begins.
    pub asr_overhead: f64,
    pub diar_overhead: f64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            save_dir: home().join("Downloads"),
            recordings_dir: home().join("Library/Mobile Documents/com~apple~CloudDocs/Recordings"),
            computer_audio: false,
            asr_rtf: 0.02,
            diar_rtf: 0.03,
            asr_overhead: 4.0,
            diar_overhead: 1.5,
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        config_dir().join("config.toml")
    }

    pub fn load() -> Config {
        std::fs::read_to_string(Self::path()).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save_to(&self, path: &std::path::Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, toml::to_string_pretty(self)?)?;
        Ok(())
    }

    /// Folds one run's speed into the estimate (an even blend of old and new).
    pub fn learn(rtf: &mut f64, overhead: f64, audio_secs: f64, took_secs: f64) {
        if audio_secs < 30.0 {
            return; // too short to say much about speed
        }
        let observed = ((took_secs - overhead) / audio_secs).max(0.001);
        *rtf = (*rtf + observed) / 2.0;
    }
}
