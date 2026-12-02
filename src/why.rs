//! Why did the agent write this?
//!
//! Kiro keeps a log of each session in ~/.kiro/sessions: every prompt, every
//! tool call with its arguments, everything it said. An edit is a tool call
//! (`str_replace`, `fs_write`, `fs_append`) naming the file and the text it
//! put there, so the edit that wrote a line can be found by that line's
//! text, and with it the prompt it was answering and what Kiro said about it.
//!
//! The log's format isn't documented and may change: anything Rift can't
//! read is skipped, and finding nothing is an answer, not an error. Only
//! the logs are read; nothing is written.
use crate::err::{Code, Error, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The tools that put text in a file, and the argument holding that text.
const EDITS: &[(&str, &str)] = &[("str_replace", "newStr"), ("fs_write", "text"), ("fs_append", "text")];
/// How many of the newest session logs are read, at most.
const LOGS: usize = 60;

/// What was found: the edit, the prompt it answered, what was said after.
pub struct Found {
    pub when: String,
    pub tool: String,
    pub prompt: String,
    pub said: String,
    pub session: String,
    pub title: String,
}

/// The newest edit of FILE (an absolute path) whose new text has LINE in it.
pub fn find(sessions: &Path, file: &Path, line: &str) -> Result<Option<Found>> {
    let line = line.trim();
    if line.chars().count() < 3 {
        return Err(Error::new(Code::BadArgs, "that line is too short to tell where it came from")
            .help("a line with a few characters of code on it"));
    }
    let mut logs: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let Ok(dirs) = std::fs::read_dir(sessions) else { return Ok(None) };
    for d in dirs.flatten() {
        let Ok(inner) = std::fs::read_dir(d.path()) else { continue };
        for s in inner.flatten() {
            let log = s.path().join("messages.jsonl");
            if let Ok(meta) = std::fs::metadata(&log) {
                logs.push((meta.modified().unwrap_or(std::time::UNIX_EPOCH), log));
            }
        }
    }
    logs.sort_by(|a, b| b.0.cmp(&a.0));
    let mut best: Option<Found> = None;
    for (_, log) in logs.into_iter().take(LOGS) {
        if let Some(found) = in_log(&log, file, line) {
            if best.as_ref().map(|b| found.when > b.when).unwrap_or(true) {
                best = Some(found);
            }
        }
    }
    Ok(best)
}

/// The newest matching edit in one session's log.
fn in_log(log: &Path, file: &Path, line: &str) -> Option<Found> {
    let text = std::fs::read_to_string(log).ok()?;
    let dir = log.parent()?;
    let title = std::fs::read_to_string(dir.join("session.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("title").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    let session = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let mut prompt = String::new();
    let mut found: Option<Found> = None;
    // What was said in the turn of the last match, after it.
    let mut turn_of_found: Option<String> = None;
    for raw in text.lines() {
        let Ok(m) = serde_json::from_str::<Value>(raw) else { continue };
        let p = &m["payload"];
        match p["type"].as_str() {
            Some("user") => {
                if let Some(c) = p["content"].as_str() {
                    prompt = c.to_string();
                }
            }
            Some("tool_call") => {
                let tool = p["toolName"].as_str().unwrap_or("");
                let Some((_, key)) = EDITS.iter().find(|(t, _)| *t == tool) else { continue };
                if p["status"].as_str() == Some("failed") {
                    continue;
                }
                let args = &p["args"];
                let path = p["filePath"].as_str().or_else(|| args["path"].as_str()).unwrap_or("");
                if !same_file(path, file) {
                    continue;
                }
                let new = args[*key].as_str().unwrap_or("");
                if !new.lines().any(|l| l.trim() == line) {
                    continue;
                }
                found = Some(Found {
                    when: m["timestamp"].as_str().unwrap_or("").to_string(),
                    tool: tool.to_string(),
                    prompt: prompt.clone(),
                    said: String::new(),
                    session: session.clone(),
                    title: title.clone(),
                });
                turn_of_found = p["turnId"].as_str().map(str::to_string);
            }
            Some("assistant") => {
                // The first thing said to you (not its thinking) after the
                // edit, in the same turn.
                if p["operationType"].as_str() != Some("Say") {
                    continue;
                }
                if let (Some(f), Some(turn)) = (found.as_mut(), turn_of_found.as_deref()) {
                    if f.said.is_empty() && p["turnId"].as_str() == Some(turn) {
                        f.said = p["content"].as_str().unwrap_or("").to_string();
                    }
                }
            }
            _ => {}
        }
    }
    found
}

/// Whether the path a log names is FILE: the same absolute path, or a path
/// that ends with FILE's own tail (a log may hold it relative to where the
/// agent was working, or through a link).
fn same_file(path: &str, file: &Path) -> bool {
    if path.is_empty() {
        return false;
    }
    let given = Path::new(path);
    if given == file {
        return true;
    }
    if let (Ok(a), Ok(b)) = (given.canonicalize(), file.canonicalize()) {
        return a == b;
    }
    !given.is_absolute() && file.ends_with(given)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = Path::new(&base).join(format!("rift-why-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn finds_the_edit_that_wrote_a_line_and_the_prompt_it_answered() {
        let root = dir();
        let file = root.join("app.ts");
        std::fs::write(&file, "let x = 2;\n").unwrap();
        let sess = root.join("sessions/abc/sess_1");
        std::fs::create_dir_all(&sess).unwrap();
        std::fs::write(sess.join("session.json"), r#"{"title":"fix the counter"}"#).unwrap();
        let path = file.display().to_string();
        let lines = [
            serde_json::json!({"timestamp": "2026-12-01T10:00:00Z", "payload": {"type": "user", "content": "make x two"}}),
            serde_json::json!({"timestamp": "2026-12-01T10:00:05Z", "payload": {"type": "tool_call", "toolName": "str_replace",
                "status": "approved", "turnId": "t1", "filePath": path, "args": {"path": path, "oldStr": "let x = 1;", "newStr": "let x = 2;"}}}),
            serde_json::json!({"timestamp": "2026-12-01T10:00:06Z", "payload": {"type": "assistant", "operationType": "Reasoning",
                "turnId": "t1", "content": "thinking"}}),
            serde_json::json!({"timestamp": "2026-12-01T10:00:07Z", "payload": {"type": "assistant", "operationType": "Say",
                "turnId": "t1", "content": "x is two now"}}),
            serde_json::json!({"timestamp": "2026-12-01T10:01:00Z", "payload": {"type": "user", "content": "unrelated"}}),
        ];
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(sess.join("messages.jsonl"), text + "not json at all\n").unwrap();
        let f = find(&root.join("sessions"), &file, "  let x = 2;  ").unwrap().expect("found");
        assert_eq!((f.prompt.as_str(), f.said.as_str(), f.tool.as_str()), ("make x two", "x is two now", "str_replace"));
        assert_eq!(f.title, "fix the counter");
        assert!(find(&root.join("sessions"), &file, "let y = 9;").unwrap().is_none(), "a line nobody wrote");
        assert!(find(&root.join("sessions"), &root.join("other.ts"), "let x = 2;").unwrap().is_none(), "another file");
        assert!(find(&root.join("nowhere"), &file, "let x = 2;").unwrap().is_none(), "no logs: nothing found, no error");
        assert!(find(&root.join("sessions"), &file, "x").is_err(), "too short to tell");
        std::fs::remove_dir_all(&root).ok();
    }
}
