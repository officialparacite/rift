//! Turning a message into a change, and applying it.
//!
//! Every change Rift makes is a unified diff applied with `git apply`, so
//! moved code still lands (git finds it at an offset), code that changed
//! under you is refused instead of mangled, and the same patch applied
//! backwards is the undo.
use crate::err::{Code, Error, Result};
use crate::proto::{Message, Place};
use crate::run::{git_write, Out};
use crate::scan::Repo;
use std::path::{Path, PathBuf};

/// What a change would do, as a patch nobody has applied yet.
#[derive(Debug)]
pub struct Patch {
    pub text: String,
    /// The files it touches, in the order the patch names them.
    pub files: Vec<String>,
}

/// A message turned into a patch. A `code` message with `replace_with` says
/// "put this in place of those lines"; a `change` message carries its diff
/// already.
pub fn of(root: &Path, message: &Message) -> Result<Patch> {
    match message {
        Message::Change { diff, .. } => {
            let text = if diff.ends_with('\n') { diff.clone() } else { format!("{diff}\n") };
            Ok(Patch { files: files_in(&text), text })
        }
        Message::Code { places } => {
            let mut text = String::new();
            let mut files = Vec::new();
            for place in places {
                let Some(new) = place.replace_with.as_deref() else {
                    return Err(Error::new(
                        Code::BadMessage,
                        format!("nothing to put in {} lines {}-{}", place.file, place.first, place.last),
                    )
                    .help("an answer fills in \"replace_with\" with the code to put there"));
                };
                text.push_str(&one(root, place, new)?);
                files.push(place.file.clone());
            }
            Ok(Patch { text, files })
        }
    }
}

/// A patch for one place: the lines as the file has them now, out; the code
/// the message brought, in.
fn one(root: &Path, place: &Place, new: &str) -> Result<String> {
    let path = root.join(&place.file);
    let text = std::fs::read_to_string(&path).map_err(|e| {
        Error::new(Code::NoSuchFile, format!("can't read {}: {e}", place.file)).at(root.display().to_string())
    })?;
    let lines: Vec<&str> = split(&text);
    let (first, last) = (place.first as usize, place.last as usize);
    if first > lines.len() {
        return Err(Error::new(
            Code::BadMessage,
            format!("{} has {} lines, so line {} isn't there", place.file, lines.len(), first),
        )
        .help("the file changed since the message was made: read it again"));
    }
    let mut last = last.min(lines.len());
    let mut first = first;
    // The message carries the lines as they were. If the file still has them
    // where it says, the change goes there; if the code moved, it is found by
    // its text (as git apply finds a hunk at an offset); if it changed, the
    // change is refused rather than put in the wrong place.
    let want = if place.code.is_empty() { Vec::new() } else { split(&place.code) };
    if !want.is_empty() && lines.get(first - 1..last).map(|here| here != want.as_slice()).unwrap_or(true) {
        let room = lines.len().saturating_sub(want.len()) + 1;
        let found: Vec<usize> = (1..=room).filter(|&i| lines[i - 1..i - 1 + want.len()] == want[..]).collect();
        match found.len() {
            1 => {
                first = found[0];
                last = first + want.len() - 1;
            }
            0 => {
                return Err(Error::new(
                    Code::ApplyFailed,
                    format!("those lines in {} aren't there any more", place.file),
                )
                .help("they changed since the message was made: open the file again and send the new ones")
                .at(root.display().to_string()))
            }
            n => {
                return Err(Error::new(
                    Code::ApplyFailed,
                    format!("those lines are in {} {n} times now, so Rift can't tell which to change", place.file),
                )
                .help("send a few more lines around them, so there is only one place they fit")
                .at(root.display().to_string()))
            }
        }
    }
    let old: Vec<&str> = lines[first - 1..last].to_vec();
    // The code a message carries may be written with or without a last
    // newline, and an empty replacement deletes the lines.
    let added: Vec<&str> = if new.is_empty() { Vec::new() } else { split(new) };
    let mut out = format!("--- a/{0}\n+++ b/{0}\n", place.file);
    let (first, last) = (first, last);
    let _ = last;
    out.push_str(&format!("@@ -{},{} +{},{} @@\n", first, old.len(), first, added.len()));
    for line in &old {
        out.push('-');
        out.push_str(line);
        out.push('\n');
    }
    for line in &added {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

/// Lines without the trailing empty piece a last newline leaves.
fn split(text: &str) -> Vec<&str> {
    let body = text.strip_suffix('\n').unwrap_or(text);
    if body.is_empty() {
        return Vec::new();
    }
    body.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect()
}

/// The paths a unified diff names, as git writes them.
pub fn files_in(patch: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in patch.split('\n') {
        if let Some(rest) = line.strip_prefix("+++ ") {
            let path = rest.split('\t').next().unwrap_or("").trim();
            let path = path.strip_prefix("b/").unwrap_or(path);
            if path != "/dev/null" && !path.is_empty() && !out.contains(&path.to_string()) {
                out.push(path.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("--- ") {
            // A file the patch deletes has /dev/null on the + side.
            let path = rest.split('\t').next().unwrap_or("").trim();
            let path = path.strip_prefix("a/").unwrap_or(path);
            if path != "/dev/null" && !path.is_empty() && !out.contains(&path.to_string()) {
                out.push(path.to_string());
            }
        }
    }
    out
}

/// Only the parts of a patch that touch `keep`, so a change can be applied
/// file by file. git apply takes a patch whole, which is what makes it all or
/// nothing; this is how "leave that file out" is done before it runs.
pub fn only(patch: &str, keep: &[String]) -> String {
    let mut out = String::new();
    let mut taking = false;
    for line in patch.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        if bare.starts_with("diff --git ") || bare.starts_with("--- ") {
            let of = files_in(bare);
            if bare.starts_with("diff --git ") {
                // "diff --git a/x b/y": the second path is the one it becomes.
                let last = bare.split(' ').next_back().unwrap_or("");
                let path = last.strip_prefix("b/").unwrap_or(last);
                taking = keep.iter().any(|k| k == path);
            } else if let Some(first) = of.first() {
                taking = keep.iter().any(|k| k == first);
            }
        }
        if taking {
            out.push_str(line);
        }
    }
    out
}

/// Where Rift keeps the patches it applied, so `u` can put them back. In
/// /tmp on purpose: a restart is allowed to forget them.
pub fn keep_dir() -> Result<PathBuf> {
    let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
    let dir = Path::new(&base).join("rift-undo");
    std::fs::create_dir_all(&dir).map_err(|e| crate::err::io("can't make the undo folder", e))?;
    Ok(dir)
}

/// Applies a patch to a repository, all of it or none. `reverse` undoes one.
/// `check` only asks whether it would land.
pub fn apply(repo: &Repo, patch: &str, reverse: bool, check: bool) -> Result<Out> {
    let dir = &repo.top;
    let file = write_temp(patch)?;
    let mut args: Vec<String> = vec!["apply".into()];
    if check {
        args.push("--check".into());
    }
    if reverse {
        args.push("--reverse".into());
    }
    // --recount: a patch whose @@ counts are off (an agent wrote them by
    // hand) still lands, since the lines themselves say what they are.
    args.push("--recount".into());
    args.push("--unidiff-zero".into());
    args.push(file.display().to_string());
    let out = git_write(dir, &args)?;
    let _ = std::fs::remove_file(&file);
    if out.ok() {
        return Ok(out);
    }
    let why = out.why();
    let help = if why.contains("does not apply") || why.contains("patch failed") {
        "those lines changed since the message was made: read the file again and try once more"
    } else if why.contains("already exists") {
        "something already made that file"
    } else {
        "git apply refused it"
    };
    Err(Error::new(
        Code::ApplyFailed,
        if why.is_empty() { "git apply refused the change".into() } else { why },
    )
    .help(help)
    .at(dir.display().to_string()))
}

/// A patch in a file of its own, for git apply to read.
pub fn write_temp(patch: &str) -> Result<PathBuf> {
    let dir = keep_dir()?;
    let name = format!("patch-{}-{}.diff", std::process::id(), now());
    let file = dir.join(name);
    std::fs::write(&file, patch).map_err(|e| crate::err::io("can't write the patch", e))?;
    Ok(file)
}

fn now() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros())
        .unwrap_or(0)
}

/// Keeps a patch, so the change it made can be undone. The path comes back.
pub fn remember(patch: &str) -> Result<PathBuf> {
    let dir = keep_dir()?;
    let file = dir.join(format!("undo-{}-{}.diff", std::process::id(), now()));
    std::fs::write(&file, patch).map_err(|e| crate::err::io("can't write the undo", e))?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANY: &str = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-one\n+ONE\n\
diff --git a/b/c.txt b/b/c.txt\n--- a/b/c.txt\n+++ b/b/c.txt\n@@ -1 +1 @@\n-two\n+TWO\n";

    #[test]
    fn reads_the_paths_a_patch_names() {
        assert_eq!(files_in(MANY), vec!["a.txt".to_string(), "b/c.txt".to_string()]);
        // A new file has /dev/null on the old side, a deleted one on the new.
        assert_eq!(files_in("--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+x\n"), vec!["new.txt".to_string()]);
        assert_eq!(files_in("--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n"), vec!["gone.txt".to_string()]);
    }

    #[test]
    fn takes_only_the_files_asked_for() {
        let kept = only(MANY, &["b/c.txt".to_string()]);
        assert!(kept.contains("b/c.txt") && kept.contains("+TWO"), "{kept}");
        assert!(!kept.contains("a.txt") && !kept.contains("+ONE"), "{kept}");
        assert_eq!(only(MANY, &[]), "");
        assert_eq!(only(MANY, &["a.txt".into(), "b/c.txt".into()]), MANY);
    }

    #[test]
    fn a_place_with_an_answer_becomes_a_patch() {
        let dir = tempdir();
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let place = Place { file: "a.txt".into(), first: 2, last: 2, code: "two".into(),
            replace_with: Some("TWO\nand a half".into()), note: None };
        let p = of(&dir, &Message::Code { places: vec![place] }).unwrap();
        assert_eq!(p.files, vec!["a.txt".to_string()]);
        assert_eq!(p.text, "--- a/a.txt\n+++ b/a.txt\n@@ -2,1 +2,2 @@\n-two\n+TWO\n+and a half\n", "{}", p.text);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_empty_answer_takes_the_lines_out() {
        let dir = tempdir();
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let place = Place { file: "a.txt".into(), first: 1, last: 2, code: "one\ntwo".into(),
            replace_with: Some(String::new()), note: None };
        let p = of(&dir, &Message::Code { places: vec![place] }).unwrap();
        assert_eq!(p.text, "--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,0 @@\n-one\n-two\n", "{}", p.text);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_place_past_the_end_of_the_file_says_so() {
        let dir = tempdir();
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        let place = Place { file: "a.txt".into(), first: 9, last: 9, code: String::new(),
            replace_with: Some("x".into()), note: None };
        let e = of(&dir, &Message::Code { places: vec![place] }).unwrap_err();
        assert_eq!(e.code, Code::BadMessage);
        assert!(e.message.contains("has 1 lines"), "{}", e.message);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_code_message_with_no_answer_in_it_is_not_a_change() {
        let dir = tempdir();
        let place = Place { file: "a.txt".into(), first: 1, last: 1, code: "one".into(), replace_with: None, note: None };
        let e = of(&dir, &Message::Code { places: vec![place] }).unwrap_err();
        assert!(e.message.contains("nothing to put in"), "{}", e.message);
        std::fs::remove_dir_all(&dir).ok();
    }

    fn tempdir() -> PathBuf {
        let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        let dir = Path::new(&base).join(format!("rift-test-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}

#[cfg(test)]
mod moved {
    use super::*;
    use crate::proto::{Message, Place};

    fn dir_with(text: &str) -> PathBuf {
        let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        let dir = Path::new(&base).join(format!("rift-moved-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), text).unwrap();
        dir
    }
    fn place(first: u32, last: u32, code: &str, new: &str) -> Message {
        Message::Code {
            places: vec![Place { file: "a.txt".into(), first, last, code: code.into(),
                replace_with: Some(new.into()), note: None }],
        }
    }

    #[test]
    fn code_that_moved_is_found_by_its_text() {
        // The message says lines 2-2, but two lines were added above since.
        let dir = dir_with("new\nalso new\none\ntwo\nthree\n");
        let p = of(&dir, &place(2, 2, "two", "TWO")).unwrap();
        assert!(p.text.contains("@@ -4,1 +4,1 @@"), "{}", p.text);
        assert!(p.text.contains("-two\n+TWO\n"), "{}", p.text);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn code_that_changed_under_you_is_refused_not_guessed() {
        let dir = dir_with("one\nsomething else\nthree\n");
        let e = of(&dir, &place(2, 2, "two", "TWO")).unwrap_err();
        assert_eq!(e.code, Code::ApplyFailed);
        assert!(e.message.contains("aren't there any more"), "{}", e.message);
        assert!(e.help.unwrap().contains("send the new ones"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn code_that_is_now_in_two_places_is_refused_too() {
        let dir = dir_with("two\none\ntwo\nthree\n");
        // Line 2 says "one" now, so it looks for "two" and finds it twice.
        let e = of(&dir, &place(2, 2, "two", "TWO")).unwrap_err();
        assert!(e.message.contains("2 times now"), "{}", e.message);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_block_of_several_lines_moves_as_one() {
        let dir = dir_with("header\none\ntwo\nthree\n");
        let p = of(&dir, &place(1, 2, "two\nthree", "TWO\nTHREE")).unwrap();
        assert!(p.text.contains("@@ -3,2 +3,2 @@"), "{}", p.text);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_message_with_no_code_in_it_changes_the_lines_it_names() {
        let dir = dir_with("one\ntwo\nthree\n");
        let p = of(&dir, &place(2, 2, "", "TWO")).unwrap();
        assert!(p.text.contains("@@ -2,1 +2,1 @@\n-two\n+TWO\n"), "{}", p.text);
        std::fs::remove_dir_all(&dir).ok();
    }
}
