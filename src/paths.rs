//! Turning what a terminal types on drag and drop into a path, and naming saved transcripts.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::config::home;

/// A path as typed, pasted or dropped: surrounding quotes, `file://`, backslash escapes
/// (`W\ Main\ St.m4a`, as Terminal and iTerm drop it) and a leading `~` are all undone.
pub fn resolve(raw: &str) -> PathBuf {
    let mut s = raw.trim().trim_end_matches(['\r', '\n']).trim().to_string();
    for q in ['\'', '"'] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            s = s[1..s.len() - 1].to_string();
        }
    }
    if let Some(rest) = s.strip_prefix("file://") {
        s = rest.replace("%20", " ");
    }
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    if out == "~" {
        return home();
    }
    if let Some(rest) = out.strip_prefix("~/") {
        return home().join(rest);
    }
    PathBuf::from(out)
}

/// Moves a file to the Trash (`~/.Trash`), under a free name, so a deletion can be undone.
pub fn trash(p: &Path) -> anyhow::Result<()> {
    // `TRANSCRIBE_TRASH` stands in for the Trash in tests.
    let bin = std::env::var_os("TRANSCRIBE_TRASH").map(PathBuf::from).unwrap_or_else(|| home().join(".Trash"));
    let name = p.file_name().ok_or_else(|| anyhow::anyhow!("not a file"))?.to_string_lossy().to_string();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (name.clone(), String::new()),
    };
    let target = std::iter::once(bin.join(&name))
        .chain((2..).map(|n| bin.join(format!("{stem} {n}{ext}"))))
        .find(|t| !t.exists())
        .unwrap();
    if std::fs::rename(p, &target).is_err() {
        // Another volume: copy into the Trash, then remove the original.
        std::fs::copy(p, &target).map_err(|e| anyhow::anyhow!("could not move it to the Trash: {e}"))?;
        std::fs::remove_file(p)?;
    }
    Ok(())
}

/// `~/…` for display, and iCloud Drive by its own name.
pub fn tilde(p: &Path) -> String {
    let h = home();
    if let Ok(rest) = p.strip_prefix(h.join("Library/Mobile Documents/com~apple~CloudDocs")) {
        let rest = rest.display().to_string();
        return if rest.is_empty() {
            "iCloud Drive".into()
        } else {
            format!("iCloud Drive › {}", rest.replace('/', " › "))
        };
    }
    match p.strip_prefix(&h) {
        Ok(rest) if !h.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => p.display().to_string(),
    }
}

/// The lowest free `Transcript-NNNN` in `dir`: 0001 and up, filling gaps, whatever the extension
/// or letter case of the files already there.
pub fn next_name(dir: &Path) -> String {
    next_numbered(&[dir], "Transcript")
}

/// The lowest free `<prefix>-NNNN` across `dirs`, counting iCloud placeholders
/// (`.<name>.icloud`) and unfinished recordings.
pub fn next_numbered(dirs: &[&Path], prefix: &str) -> String {
    let want = format!("{}-", prefix.to_lowercase());
    let taken: HashSet<u32> = dirs
        .iter()
        .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            let stem = name.trim_start_matches('.').split('.').next()?.to_string();
            let num = stem.strip_prefix(want.as_str())?;
            (!num.is_empty() && num.chars().all(|c| c.is_ascii_digit())).then(|| num.parse().ok()).flatten()
        })
        .collect();
    let n = (1..).find(|n| !taken.contains(n)).unwrap_or(1);
    format!("{prefix}-{n:04}")
}

/// The file a typed name saves to: `.md` unless the name already has an extension.
pub fn save_target(dir: &Path, name: &str) -> PathBuf {
    let name = name.trim();
    if Path::new(name).extension().is_some() { dir.join(name) } else { dir.join(format!("{name}.md")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropped_paths_resolve() {
        assert_eq!(resolve("/a/W\\ Main\\ St.m4a "), PathBuf::from("/a/W Main St.m4a"));
        assert_eq!(resolve("'/a/W Main St.m4a'"), PathBuf::from("/a/W Main St.m4a"));
        assert_eq!(resolve("\"/a/b c.wav\"\n"), PathBuf::from("/a/b c.wav"));
        assert_eq!(resolve("file:///a/b%20c.wav"), PathBuf::from("/a/b c.wav"));
        assert_eq!(resolve("~/x.m4a"), home().join("x.m4a"));
    }

    #[test]
    fn next_name_is_the_lowest_free_number() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(next_name(d.path()), "Transcript-0001");
        for f in
            ["Transcript-0001.md", "transcript-0002.txt", "Transcript-0003.md", "Transcript-0005.md", "Transcript-x.md"]
        {
            std::fs::write(d.path().join(f), "").unwrap();
        }
        assert_eq!(next_name(d.path()), "Transcript-0004");
        std::fs::write(d.path().join("Transcript-0004.md"), "").unwrap();
        assert_eq!(next_name(d.path()), "Transcript-0006");
    }

    #[test]
    fn recording_numbers_count_icloud_placeholders() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("Recording-0001.m4a"), "").unwrap();
        std::fs::write(d.path().join(".Recording-0002.m4a.icloud"), "").unwrap();
        assert_eq!(next_numbered(&[d.path()], "Recording"), "Recording-0003");
    }

    #[test]
    fn save_target_adds_md_only_without_an_extension() {
        let d = Path::new("/x");
        assert_eq!(save_target(d, "Transcript-0001"), PathBuf::from("/x/Transcript-0001.md"));
        assert_eq!(save_target(d, "notes.txt"), PathBuf::from("/x/notes.txt"));
    }
}
