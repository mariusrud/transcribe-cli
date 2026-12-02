//! Recent Apple Voice Memos recordings, newest first.
//!
//! Voice Memos keeps its recordings and their titles in a group container that macOS guards
//! (TCC): a terminal can read it only with Full Disk Access, which the author grants in System
//! Settings himself. Without it the listing is `Blocked`, never an empty list.
//! Titles come from the app's `CloudRecordings.db` (read with the system `sqlite3`, read-only);
//! without it, the `.m4a` files are listed by date under their file names.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::config::home;

/// Seconds between the Unix epoch and Core Data's (2001-01-01).
const CORE_DATA_EPOCH: f64 = 978_307_200.0;

pub struct Memo {
    pub title: String,
    /// Unix seconds.
    pub date: Option<i64>,
    pub duration: Option<f64>,
    pub path: PathBuf,
    /// Bytes on disk.
    pub size: u64,
}

pub enum Memos {
    Loaded(Vec<Memo>),
    /// macOS refused: the terminal lacks Full Disk Access.
    Blocked,
    /// No Voice Memos library on this Mac.
    Missing,
}

/// The recordings folder; `TRANSCRIBE_VOICE_MEMOS_DIR` overrides it (tests).
pub fn dir() -> PathBuf {
    std::env::var_os("TRANSCRIBE_VOICE_MEMOS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join("Library/Group Containers/group.com.apple.VoiceMemos.shared/Recordings"))
}

pub fn load(limit: usize) -> Memos {
    let dir = dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::PermissionDenied => return Memos::Blocked,
        Err(_) => return Memos::Missing,
    };
    let files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("m4a")))
        .collect();
    let mut memos = from_db(&dir, limit).unwrap_or_else(|| from_files(files));
    memos.truncate(limit);
    Memos::Loaded(memos)
}

fn sqlite(db: &Path, sql: &str) -> Option<Vec<Value>> {
    let out = Command::new("/usr/bin/sqlite3").args(["-readonly", "-json"]).arg(db).arg(sql).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        return Some(vec![]);
    }
    serde_json::from_str::<Vec<Value>>(&text).ok()
}

/// Titled recordings from the app's database. The schema has changed across macOS releases, so
/// only the columns present are used: the user's title is `ZENCRYPTEDTITLE` (plain text despite
/// the name) on recent releases and `ZCUSTOMLABEL` before. Recently Deleted (`ZEVICTIONDATE`
/// set) and recordings not downloaded from iCloud (no file) are left out.
fn from_db(dir: &Path, limit: usize) -> Option<Vec<Memo>> {
    let db = dir.join("CloudRecordings.db");
    if !db.is_file() {
        return None;
    }
    let cols: Vec<String> = sqlite(&db, "PRAGMA table_info(ZCLOUDRECORDING)")?
        .iter()
        .filter_map(|c| c["name"].as_str().map(str::to_string))
        .collect();
    let has = |c: &str| cols.iter().any(|x| x == c);
    if !has("ZPATH") || !has("ZDATE") {
        return None;
    }
    let titles: Vec<String> =
        ["ZENCRYPTEDTITLE", "ZCUSTOMLABEL"].iter().filter(|c| has(c)).map(|c| format!("NULLIF({c}, '')")).collect();
    let title = if titles.is_empty() { "NULL".into() } else { format!("COALESCE({})", titles.join(", ")) };
    let duration = if has("ZDURATION") { "ZDURATION" } else { "NULL" };
    let deleted = if has("ZEVICTIONDATE") { "AND ZEVICTIONDATE IS NULL" } else { "" };
    let sql = format!(
        "SELECT {title} AS title, ZDATE AS date, {duration} AS duration, ZPATH AS path FROM ZCLOUDRECORDING \
         WHERE ZPATH IS NOT NULL {deleted} ORDER BY ZDATE DESC LIMIT {}",
        limit * 2
    );
    let rows = sqlite(&db, &sql)?;
    Some(
        rows.iter()
            .filter_map(|r| {
                let stored = PathBuf::from(r["path"].as_str()?);
                // Older releases stored an absolute path, newer ones the bare file name.
                let path =
                    if stored.is_absolute() && stored.is_file() { stored } else { dir.join(stored.file_name()?) };
                if !path.is_file() {
                    return None;
                }
                let title = r["title"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| path.file_stem().unwrap_or_default().to_string_lossy().to_string());
                Some(Memo {
                    title,
                    date: r["date"].as_f64().map(|d| (d + CORE_DATA_EPOCH) as i64),
                    duration: r["duration"].as_f64(),
                    size: std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
                    path,
                })
            })
            .collect(),
    )
}

fn from_files(files: Vec<PathBuf>) -> Vec<Memo> {
    let mut memos: Vec<Memo> = files
        .into_iter()
        .map(|p| {
            let date = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
            Memo {
                title: p.file_stem().unwrap_or_default().to_string_lossy().to_string(),
                date,
                duration: None,
                size: std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0),
                path: p,
            }
        })
        .collect();
    memos.sort_by_key(|m| std::cmp::Reverse(m.date));
    memos
}

/// The app macOS asks about for Full Disk Access: the `.app` this process runs under, found by
/// walking up the parent processes. Rex runs its shells under a separate host app, Herdr Core,
/// so naming `TERM_PROGRAM` (which says "ghostty" there) would point at the wrong app.
pub fn host_app() -> Option<(String, PathBuf)> {
    let mut pid = std::process::id().to_string();
    for _ in 0..12 {
        let out = Command::new("/bin/ps").args(["-o", "ppid=,comm=", "-p", &pid]).output().ok()?;
        let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let (ppid, comm) = line.split_once(' ')?;
        if let Some(at) = comm.find(".app/") {
            let bundle = PathBuf::from(&comm[..at + 4]);
            let name = bundle.file_stem()?.to_string_lossy().to_string();
            return Some((name, bundle));
        }
        if ppid.trim() == "1" || ppid.trim() == "0" {
            return None;
        }
        pid = ppid.trim().to_string();
    }
    None
}

/// "880 KB", "2.9 MB", "1.2 GB" (decimal units, as Finder shows them).
pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{:.0} KB", (b / 1e3).max(1.0))
    }
}

/// "Today 14:05", "Yesterday 09:12", "Nov 24 10:30", or with the year when it is not this one.
pub fn when(unix: i64) -> String {
    let parts = |t: i64| {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let t = t as libc::time_t;
        // SAFETY: valid pointers to a time_t and a tm for the duration of the call.
        unsafe { libc::localtime_r(&t, &mut tm) };
        (tm.tm_year + 1900, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_yday)
    };
    let now =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (y, mo, d, h, mi, yd) = parts(unix);
    let (ny, _, _, _, _, nyd) = parts(now);
    let (py, _, _, _, _, pyd) = parts(now - 86_400);
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let day = if (y, yd) == (ny, nyd) {
        "Today".to_string()
    } else if (y, yd) == (py, pyd) {
        "Yesterday".to_string()
    } else if y == ny {
        format!("{} {d}", MONTHS[mo as usize])
    } else {
        format!("{} {d}, {y}", MONTHS[mo as usize])
    };
    format!("{day} {h:02}:{mi:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_titles_newest_first_skipping_deleted_and_missing() {
        let d = tempfile::tempdir().unwrap();
        for f in ["a.m4a", "b.m4a", "c.m4a"] {
            std::fs::write(d.path().join(f), "x").unwrap();
        }
        let db = d.path().join("CloudRecordings.db");
        let sql = "CREATE TABLE ZCLOUDRECORDING (Z_PK INTEGER PRIMARY KEY, ZDATE TIMESTAMP, ZDURATION FLOAT, \
            ZEVICTIONDATE TIMESTAMP, ZCUSTOMLABEL VARCHAR, ZENCRYPTEDTITLE VARCHAR, ZPATH VARCHAR); \
            INSERT INTO ZCLOUDRECORDING VALUES (1, 100, 60, NULL, '20261124 101500', 'W Main St', 'a.m4a'); \
            INSERT INTO ZCLOUDRECORDING VALUES (2, 300, 30, NULL, 'Kitchen idea', '', '/old/abs/b.m4a'); \
            INSERT INTO ZCLOUDRECORDING VALUES (3, 400, 10, 500, 'Deleted', NULL, 'c.m4a'); \
            INSERT INTO ZCLOUDRECORDING VALUES (4, 500, 10, NULL, 'In iCloud only', NULL, 'gone.m4a');";
        assert!(Command::new("/usr/bin/sqlite3").arg(&db).arg(sql).status().unwrap().success());
        let memos = from_db(d.path(), 10).unwrap();
        let got: Vec<&str> = memos.iter().map(|m| m.title.as_str()).collect();
        assert_eq!(got, ["Kitchen idea", "W Main St"]);
        assert_eq!(memos[0].path, d.path().join("b.m4a"));
        assert_eq!(memos[1].date, Some(100 + 978_307_200));
        assert_eq!(memos[1].duration, Some(60.0));
        assert_eq!(memos[1].size, 1);
    }

    #[test]
    fn sizes_read_like_finder() {
        assert_eq!(size(2_899_819), "2.9 MB");
        assert_eq!(size(37_854_751), "37.9 MB");
        assert_eq!(size(880_000), "880 KB");
        assert_eq!(size(1_200_000_000), "1.2 GB");
    }

    #[test]
    fn without_a_database_files_list_by_name() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("20261124 101500.m4a"), "x").unwrap();
        assert!(from_db(d.path(), 10).is_none());
        let memos = from_files(vec![d.path().join("20261124 101500.m4a")]);
        assert_eq!(memos[0].title, "20261124 101500");
    }
}
