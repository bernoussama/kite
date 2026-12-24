//! Bounded Markdown memory (`user.md`, `instructions.md`, `memory.md`) and the
//! structured `history.jsonl` command timing trace.

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Files read into the system prompt, in this order.
pub const MEMORY_FILES: [&str; 3] = ["user.md", "instructions.md", "memory.md"];
/// Per-file byte budget.
pub const MAX_FILE_BYTES: usize = 16 * 1024;
/// Total byte budget across all memory files.
pub const MAX_TOTAL_BYTES: usize = 32 * 1024;
pub const HISTORY_FILE: &str = "history.jsonl";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedFile {
    pub name: String,
    pub text: String,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedMemory {
    pub files: Vec<LoadedFile>,
    pub truncated: bool,
}

impl LoadedMemory {
    /// Render the loaded files for the system prompt; empty when nothing was loaded.
    pub fn render(&self) -> String {
        let mut sections = String::new();
        for file in &self.files {
            let text = file.text.trim();
            if text.is_empty() {
                continue;
            }
            sections.push_str(&format!("\n## {}\n{}\n", file.name, text));
            if file.truncated {
                sections.push_str("(truncated)\n");
            }
        }
        if sections.is_empty() {
            return String::new();
        }
        let mut out = String::from("# Memory\n");
        out.push_str(&sections);
        if self.truncated {
            out.push_str("\n(Memory was truncated to fit the prompt budget.)\n");
        }
        out
    }
}

/// Load optional `user.md`, `instructions.md` and `memory.md` from `dir`,
/// bounding every file and the total bytes read.
pub fn load(dir: &Path) -> LoadedMemory {
    let mut memory = LoadedMemory::default();
    let mut remaining = MAX_TOTAL_BYTES;
    for name in MEMORY_FILES {
        if remaining == 0 {
            // Still note that there was more to read.
            if dir.join(name).is_file() {
                memory.truncated = true;
            }
            continue;
        }
        let limit = MAX_FILE_BYTES.min(remaining);
        match read_bounded(&dir.join(name), limit) {
            Ok(Some((raw, file_truncated))) => {
                let text = decode_utf8_prefix(&raw, file_truncated);
                let used = text.len().min(limit);
                remaining = remaining.saturating_sub(used);
                if file_truncated {
                    memory.truncated = true;
                }
                memory.files.push(LoadedFile {
                    name: name.into(),
                    text,
                    truncated: file_truncated,
                });
            }
            Ok(None) => {}
            Err(_) => {
                // A missing or unreadable memory file is not fatal; memory is optional.
            }
        }
    }
    memory
}

/// Build a system prompt from the base instructions plus loaded Markdown memory.
pub fn system_prompt(dir: &Path, instructions: &str) -> String {
    let memory = load(dir).render();
    if memory.is_empty() {
        format!("{}\n", instructions.trim_end())
    } else {
        format!("{}\n\n{}", instructions.trim_end(), memory.trim_end())
    }
}

fn read_bounded(path: &Path, limit: usize) -> io::Result<Option<(Vec<u8>, bool)>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    let truncated = bytes.len() > limit;
    if truncated {
        bytes.truncate(limit);
    }
    Ok(Some((bytes, truncated)))
}

fn decode_utf8_prefix(bytes: &[u8], truncated: bool) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(err) => {
            let valid = err.valid_up_to();
            let mut text = String::from_utf8_lossy(&bytes[..valid]).into_owned();
            if !truncated {
                // Keep replacement characters for genuinely corrupt files, but not for a
                // byte that was cut off by the cap.
                text.push('\u{FFFD}');
            }
            text
        }
    }
}

/// Append a durable note as a Markdown bullet to `memory.md`.
pub fn append_note(dir: &Path, note: &str) -> io::Result<()> {
    let note = note.trim();
    if note.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let path = dir.join("memory.md");
    let body = note.replace("\r\n", "\n").replace('\n', "\n  ");
    let line = format!("- {body}\n");
    let existing = fs::read(&path).unwrap_or_default();
    let needs_newline = !existing.is_empty() && !existing.ends_with(b"\n");
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    if needs_newline {
        file.write_all(b"\n")?;
    }
    file.write_all(line.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

/// One command's timings and outcome, written as a JSON line to `history.jsonl`.
/// It never carries request text, model output or secrets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandTiming {
    pub stt_ms: u64,
    pub first_action_ms: Option<u64>,
    pub total_ms: u64,
    pub turns: usize,
    pub outcome: String,
}

pub fn history_path(dir: &Path) -> PathBuf {
    dir.join(HISTORY_FILE)
}

/// Append one `CommandTiming` line to `history.jsonl`.
pub fn append_timing(dir: &Path, timing: &CommandTiming) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut line = serde_json::to_vec(timing).map_err(io::Error::other)?;
    line.push(b'\n');
    let path = history_path(dir);
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(&line)?;
    file.flush()?;
    Ok(())
}

impl CommandTiming {
    pub fn record(&self, dir: &Path) -> io::Result<()> {
        append_timing(dir, self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_memory_is_empty_and_files_render_in_order() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).render().is_empty());
        fs::write(
            dir.path().join("user.md"),
            "Oussama, prefers concise answers.\n",
        )
        .unwrap();
        fs::write(dir.path().join("memory.md"), "- Uses Hyprland\n").unwrap();
        let loaded = load(dir.path());
        assert_eq!(
            loaded
                .files
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>(),
            ["user.md", "memory.md"]
        );
        let rendered = loaded.render();
        assert!(rendered.find("user.md").unwrap() < rendered.find("memory.md").unwrap());
        assert!(rendered.contains("prefers concise"));
        assert!(system_prompt(dir.path(), "Base.").contains("Base."));
    }

    #[test]
    fn oversized_files_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let big = "x".repeat(MAX_FILE_BYTES * 2);
        fs::write(dir.path().join("user.md"), &big).unwrap();
        let loaded = load(dir.path());
        assert!(loaded.truncated);
        assert_eq!(loaded.files.len(), 1);
        assert!(loaded.files[0].truncated);
        assert!(loaded.files[0].text.len() <= MAX_FILE_BYTES);

        // Total budget across all three files.
        let dir = tempfile::tempdir().unwrap();
        for name in MEMORY_FILES {
            fs::write(dir.path().join(name), "y".repeat(MAX_FILE_BYTES)).unwrap();
        }
        let loaded = load(dir.path());
        let total: usize = loaded.files.iter().map(|f| f.text.len()).sum();
        assert!(total <= MAX_TOTAL_BYTES, "{total}");
        assert!(loaded.truncated);
    }

    #[test]
    fn append_note_creates_and_extends_memory_markdown() {
        let dir = tempfile::tempdir().unwrap();
        append_note(dir.path(), "Likes short answers").unwrap();
        append_note(dir.path(), "Uses Omarchy\nwith Hyprland").unwrap();
        let text = fs::read_to_string(dir.path().join("memory.md")).unwrap();
        assert_eq!(
            text,
            "- Likes short answers\n- Uses Omarchy\n  with Hyprland\n"
        );
        assert!(load(dir.path()).render().contains("Likes short answers"));
    }

    #[test]
    fn timing_entries_are_jsonl_and_have_no_text_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let entry = CommandTiming {
            stt_ms: 120,
            first_action_ms: Some(45),
            total_ms: 900,
            turns: 3,
            outcome: "done".into(),
        };
        entry.record(dir.path()).unwrap();
        let second = CommandTiming {
            outcome: "stopped".into(),
            ..entry.clone()
        };
        second.record(dir.path()).unwrap();
        let text = fs::read_to_string(history_path(dir.path())).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        let parsed: CommandTiming = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(parsed, entry);
        assert!(lines[0].contains("\"first_action_ms\":45"));
        assert_eq!(
            serde_json::from_str::<CommandTiming>(lines[1])
                .unwrap()
                .outcome,
            "stopped"
        );
    }
}
