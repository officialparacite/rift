//! Turning a message into a change, and applying it.
//!
//! Every change Rift makes is a unified diff applied with `git apply`, so
//! moved code still lands (git finds it at an offset), code that changed
//! under you is refused instead of mangled, and the same patch applied
//! backwards is the undo.
use crate::err::{Code, Error, Result};
use crate::proto::{Message, Place};
use crate::run::{git_write, Out};
use std::path::{Path, PathBuf};

/// A message turned into the patch it would apply. A `code` message with
/// `replace_with` says "put this in place of those lines"; a `change`
/// message carries its diff already. Nothing is written: `files_in` says
/// which files the patch names.
pub fn of(root: &Path, message: &Message) -> Result<String> {
    match message {
        Message::Change { diff, .. } => {
            Ok(if diff.ends_with('\n') { diff.clone() } else { format!("{diff}\n") })
        }
        Message::Code { places } => {
            let mut text = String::new();
            for place in places {
                // A place with no answer points at some lines (and may say
                // something about them in its note): it changes nothing.
                let Some(new) = place.replace_with.as_deref() else { continue };
                text.push_str(&one(root, place, new)?);
            }
            Ok(text)
        }
    }
}

/// The refusal for a message that changes nothing, said about its first
/// place, for `rift apply` (`rift patch` answers with the places instead).
pub fn nothing_in(places: &[Place]) -> Error {
    let what = places
        .first()
        .map(|p| format!("nothing to put in {} lines {}-{}", p.file, p.first, p.last))
        .unwrap_or_else(|| "that message has no places".to_string());
    Error::new(Code::BadMessage, what).help("an answer fills in \"replace_with\" with the code to put there")
}

/// A patch for one place: the lines as the file has them now, out; the code
/// the message brought, in.
/// Where a place's code is in the file now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// At the lines the message says (first, last, counting from 1).
    Here(usize, usize),
    /// Somewhere else: found by its text, once.
    Moved(usize, usize),
    /// Not in the file any more: it changed since the message was made.
    Gone,
    /// In the file more than once now, so there's no telling which.
    Twice(usize),
}

/// Finds a place's code in LINES (the file as it is now). A place with no
/// code is wherever its line numbers say. The message carries the lines as
/// they were: if the file still has them where it says, that's where they
/// are; if the code moved, it is found by its text (as git apply finds a hunk
/// at an offset); if it changed, it isn't guessed at.
pub fn find(lines: &[&str], place: &Place) -> Found {
    let (first, last) = (place.first as usize, (place.last as usize).min(lines.len()));
    let want = if place.code.is_empty() { Vec::new() } else { split(&place.code) };
    if want.is_empty() {
        // No code to look for: its numbers say, if the file still has them.
        return if first >= 1 && first <= lines.len() { Found::Here(first, last.max(first)) } else { Found::Gone };
    }
    if lines.get(first.saturating_sub(1)..last).map(|here| here == want.as_slice()).unwrap_or(false) {
        return Found::Here(first, last);
    }
    if want.len() > lines.len() {
        return Found::Gone;
    }
    let room = lines.len() - want.len() + 1;
    let found: Vec<usize> = (1..=room).filter(|&i| lines[i - 1..i - 1 + want.len()] == want[..]).collect();
    match found.len() {
        0 => Found::Gone,
        1 => Found::Moved(found[0], found[0] + want.len() - 1),
        n => Found::Twice(n),
    }
}

/// The file a place names, read from the folder.
pub fn read_place(root: &Path, file: &str) -> Result<String> {
    std::fs::read_to_string(root.join(file))
        .map_err(|e| Error::new(Code::NoSuchFile, format!("can't read {file}: {e}")).at(root.display().to_string()))
}

fn one(root: &Path, place: &Place, new: &str) -> Result<String> {
    let text = read_place(root, &place.file)?;
    let lines: Vec<&str> = split(&text);
    if place.first as usize > lines.len() {
        return Err(Error::new(
            Code::BadMessage,
            format!("{} has {} lines, so line {} isn't there", place.file, lines.len(), place.first),
        )
        .help("the file changed since the message was made: read it again"));
    }
    let (first, last) = match find(&lines, place) {
        Found::Here(a, b) | Found::Moved(a, b) => (a, b),
        Found::Gone => {
            return Err(Error::new(Code::ApplyFailed, format!("those lines in {} aren't there any more", place.file))
                .help("they changed since the message was made: open the file again and send the new ones")
                .at(root.display().to_string()))
        }
        Found::Twice(n) => {
            return Err(Error::new(
                Code::ApplyFailed,
                format!("those lines are in {} {n} times now, so Rift can't tell which to change", place.file),
            )
            .help("send a few more lines around them, so there is only one place they fit")
            .at(root.display().to_string()))
        }
    };
    let old: Vec<&str> = lines[first - 1..last].to_vec();
    // The code a message carries may be written with or without a last
    // newline, and an empty replacement deletes the lines.
    let added: Vec<&str> = if new.is_empty() { Vec::new() } else { split(new) };
    let mut out = format!("--- a/{0}\n+++ b/{0}\n", place.file);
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
pub fn split(text: &str) -> Vec<&str> {
    let body = text.strip_suffix('\n').unwrap_or(text);
    if body.is_empty() {
        return Vec::new();
    }
    body.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect()
}

/// The path a `--- a/x` or `+++ b/x` line names, or None when it is
/// /dev/null (a file added or deleted has one of those).
fn side_path(line: &str) -> Option<String> {
    let (rest, pre) = if let Some(r) = line.strip_prefix("--- ") {
        (r, "a/")
    } else if let Some(r) = line.strip_prefix("+++ ") {
        (r, "b/")
    } else {
        return None;
    };
    let path = rest.split('\t').next().unwrap_or("").trim();
    let path = path.strip_prefix(pre).unwrap_or(path);
    if path.is_empty() || path == "/dev/null" {
        None
    } else {
        Some(path.to_string())
    }
}

/// The paths a unified diff names: one per file, the name it ends up with
/// (so a rename is the new name, a deletion the old one).
pub fn files_in(patch: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    walk(patch, |file, _, _| {
        if !file.is_empty() && !out.iter().any(|f| f == file) {
            out.push(file.to_string());
        }
    });
    out
}

/// What to keep out of a patch: whole files, or single changes inside them.
/// `src/x.rs@2` is that file's second change, counting from 1 in the order
/// the patch has them.
#[derive(Debug, Default)]
pub struct Picks {
    whole: Vec<String>,
    parts: Vec<(String, usize)>,
}

impl Picks {
    pub fn is_empty(&self) -> bool {
        self.whole.is_empty() && self.parts.is_empty()
    }
    /// Is any part of `file` kept?
    fn any(&self, file: &str) -> bool {
        self.whole.iter().any(|f| f == file) || self.parts.iter().any(|(f, _)| f == file)
    }
    /// Is change number `nth` of `file` kept? (A whole file keeps them all.)
    fn wants(&self, file: &str, nth: usize) -> bool {
        self.whole.iter().any(|f| f == file) || self.parts.iter().any(|(f, n)| f == file && *n == nth)
    }
}

/// Reads what `--only` named against the patch itself, so a name that isn't
/// in it is a refusal and not a silently empty change. A path that is in the
/// patch wins over the `@` reading, so a file whose name really ends in `@2`
/// still works.
pub fn picks(patch: &str, raw: &[String]) -> Result<Picks> {
    let files = files_in(patch);
    let counts = hunk_counts(patch);
    let mut picks = Picks::default();
    for item in raw {
        if files.iter().any(|f| f == item) {
            picks.whole.push(item.clone());
            continue;
        }
        if let Some((path, nth)) = item.rsplit_once('@') {
            if let Ok(nth) = nth.parse::<usize>() {
                let have = counts.iter().find(|(f, _)| f == path).map(|(_, n)| *n).unwrap_or(0);
                if nth >= 1 && nth <= have {
                    picks.parts.push((path.to_string(), nth));
                    continue;
                }
                if have > 0 {
                    return Err(Error::new(
                        Code::BadArgs,
                        format!("{path} has {have} change{} in this patch, not a {nth}th", if have == 1 { "" } else { "s" }),
                    )
                    .help("the changes of a file are numbered from 1, as rift patch lists them"));
                }
            }
        }
        return Err(Error::new(Code::BadArgs, format!("that change has nothing for {item}"))
            .help("rift patch lists the files a change touches; \"file@2\" is that file's second change"));
    }
    Ok(picks)
}

/// How many changes each file of a patch has.
fn hunk_counts(patch: &str) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    walk(patch, |file, nth, _| {
        if nth == 0 {
            if !out.iter().any(|(f, _)| f == file) {
                out.push((file.to_string(), 0));
            }
        } else if let Some(row) = out.iter_mut().find(|(f, _)| f == file) {
            row.1 = row.1.max(nth);
        }
    });
    out
}

/// Walks a patch line by line, saying for each line which file's part it is
/// in and which change inside that file (0 = the file's own header lines).
/// Headers are found by their shape, so a removed line that reads like one
/// (a diff of a diff) isn't mistaken for a file of its own: `--- ` only
/// starts a file when `+++ ` follows it and a hunk's `@@` follows that. A
/// removed `-- x` and an added `++ y` that end a hunk read exactly like that,
/// so when the hunk's own counts end on those two lines they stay its lines.
fn walk(patch: &str, mut each: impl FnMut(&str, usize, &str)) {
    let lines: Vec<&str> = patch.split_inclusive('\n').collect();
    let bare = |i: usize| lines.get(i).map(|l| l.trim_end_matches(['\n', '\r'])).unwrap_or("");
    let mut file = String::new();
    let mut nth = 0usize;
    // What the hunk being read still has to come, by its @@ counts.
    let (mut left_old, mut left_new) = (0u32, 0u32);
    for (i, line) in lines.iter().enumerate() {
        let this = bare(i);
        let header = this.starts_with("--- ")
            && bare(i + 1).starts_with("+++ ")
            && bare(i + 2).starts_with("@@")
            && !(left_old == 1 && left_new == 1);
        if let Some(rest) = this.strip_prefix("diff --git ") {
            // "diff --git a/x b/y": the second path is the one it becomes.
            let last = rest.split(' ').next_back().unwrap_or("");
            file = last.strip_prefix("b/").unwrap_or(last).to_string();
            nth = 0;
            (left_old, left_new) = (0, 0);
        } else if header {
            // The name it ends up with, else the one it had (a deletion).
            if let Some(first) = side_path(bare(i + 1)).or_else(|| side_path(this)) {
                // The same file as the "diff --git" line above, if there was one.
                if first != file {
                    file = first;
                    nth = 0;
                }
            }
            (left_old, left_new) = (0, 0);
        } else if this.starts_with("@@ ") {
            nth += 1;
            (left_old, left_new) = crate::diff::head(this).map(|h| (h.old_lines, h.new_lines)).unwrap_or((0, 0));
        } else if nth > 0 && !(this.starts_with("+++ ") && bare(i.wrapping_sub(1)).starts_with("--- ") && left_old == 0 && left_new == 0) {
            match this.chars().next() {
                Some('-') => left_old = left_old.saturating_sub(1),
                Some('+') => left_new = left_new.saturating_sub(1),
                Some(' ') => {
                    left_old = left_old.saturating_sub(1);
                    left_new = left_new.saturating_sub(1);
                }
                _ => {}
            }
        }
        each(&file, nth, line);
    }
}

/// Only the parts of a patch that `keep` names, so a change can be applied
/// file by file or change by change. git apply takes a patch whole, which is
/// what makes it all or nothing; this is how "leave that one out" is done
/// before it runs.
pub fn only(patch: &str, keep: &Picks) -> String {
    let mut out = String::new();
    walk(patch, |file, nth, line| {
        let take = if nth == 0 { keep.any(file) } else { keep.wants(file, nth) };
        if take {
            out.push_str(line);
        }
    });
    out
}

/// Where Rift keeps the patches it applied, so `u` can put them back. In
/// /tmp on purpose: a restart is allowed to forget them. Only you can read
/// it: `$TMPDIR` is yours (macOS gives each user one), and without it, on a
/// shared /tmp, the folder's name has your user id in it.
pub fn keep_dir() -> Result<PathBuf> {
    let dir = match std::env::var("TMPDIR") {
        Ok(t) if !t.is_empty() => Path::new(&t).join("rift-undo"),
        _ => PathBuf::from(format!("/tmp/rift-undo-{}", uid())),
    };
    private_dir(&dir)?;
    Ok(dir)
}

/// The user id Rift runs as.
#[cfg(unix)]
pub fn uid() -> u32 {
    // SAFETY: getuid has no preconditions and can't fail.
    unsafe { libc::getuid() }
}
#[cfg(not(unix))]
pub fn uid() -> u32 {
    0
}

/// DIR, made if it isn't there, readable by nobody else (0700). A folder
/// that is a link, or that someone else owns, is refused rather than
/// written into: on a shared /tmp another user could have made it first.
pub fn private_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(crate::err::io(&format!("can't make {}", dir.display()), e)),
        }
        let meta = std::fs::symlink_metadata(dir).map_err(|e| crate::err::io(&format!("can't read {}", dir.display()), e))?;
        if !meta.is_dir() || meta.file_type().is_symlink() || meta.uid() != uid() {
            return Err(Error::new(Code::Io, format!("{} isn't a folder of yours, so Rift won't write there", dir.display()))
                .help("remove it, or set TMPDIR to a folder only you can read"));
        }
        if meta.mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| crate::err::io(&format!("can't make {} private", dir.display()), e))?;
        }
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir).map_err(|e| crate::err::io("can't make the undo folder", e))?;
    Ok(())
}

/// Applies a patch in DIR (a repository's top, or a folder that isn't in
/// one: git apply works there too, like patch), all of it or none.
/// `reverse` undoes one; `check` only asks whether it would land. git itself
/// refuses a path that leads out of DIR.
pub fn apply(dir: &Path, patch: &str, reverse: bool, check: bool) -> Result<Out> {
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

    #[cfg(unix)]
    #[test]
    fn the_undo_folder_is_yours_alone() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempdir();
        let open = base.join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        private_dir(&open).unwrap();
        assert_eq!(std::fs::metadata(&open).unwrap().permissions().mode() & 0o777, 0o700, "made private");
        let made = base.join("made");
        private_dir(&made).unwrap();
        assert_eq!(std::fs::metadata(&made).unwrap().permissions().mode() & 0o777, 0o700, "made private from the start");
        let link = base.join("link");
        std::os::unix::fs::symlink(&made, &link).unwrap();
        assert!(private_dir(&link).is_err(), "a link is refused");
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn takes_only_the_files_asked_for() {
        let keep = |raw: &[&str]| {
            let raw: Vec<String> = raw.iter().map(|s| s.to_string()).collect();
            only(MANY, &picks(MANY, &raw).unwrap())
        };
        let kept = keep(&["b/c.txt"]);
        assert!(kept.contains("b/c.txt") && kept.contains("+TWO"), "{kept}");
        assert!(!kept.contains("a.txt") && !kept.contains("+ONE"), "{kept}");
        assert_eq!(keep(&[]), "");
        assert_eq!(keep(&["a.txt", "b/c.txt"]), MANY);
    }

    // Two changes in one file, far enough apart to be two hunks.
    const TWICE: &str = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n\
@@ -1,3 +1,3 @@\n-one\n+ONE\n two\n three\n@@ -20,3 +20,3 @@\n twenty\n-x\n+X\n z\n";

    #[test]
    fn takes_one_change_out_of_a_file_and_leaves_the_rest() {
        let pick = |raw: &str| {
            let picks = picks(TWICE, &[raw.to_string()]).unwrap();
            only(TWICE, &picks)
        };
        let first = pick("a.txt@1");
        assert!(first.contains("+ONE") && !first.contains("+X"), "{first}");
        assert!(first.starts_with("diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,3"),
            "the file's own lines come with it: {first}");
        let second = pick("a.txt@2");
        assert!(second.contains("+X") && !second.contains("+ONE"), "{second}");
        // The whole file is still the whole file.
        assert_eq!(pick("a.txt"), TWICE);
    }

    #[test]
    fn a_change_that_isnt_there_is_refused_by_name() {
        let raw = |s: &str| vec![s.to_string()];
        let e = picks(TWICE, &raw("a.txt@3")).unwrap_err();
        assert_eq!(e.code, Code::BadArgs);
        assert!(e.message.contains("has 2 changes"), "{}", e.message);
        assert!(picks(TWICE, &raw("a.txt@0")).is_err(), "changes are counted from 1");
        let e = picks(TWICE, &raw("other.txt")).unwrap_err();
        assert!(e.message.contains("nothing for other.txt"), "{}", e.message);
        // A file whose name really ends in @2 is read as that file, not as a change.
        let odd = "--- a/a@2\n+++ b/a@2\n@@ -1 +1 @@\n-x\n+y\n";
        assert_eq!(only(odd, &picks(odd, &raw("a@2")).unwrap()), odd);
    }

    #[test]
    fn a_diff_of_a_diff_is_not_mistaken_for_two_files() {
        // A removed "-- a/x" line reads as "--- a/x" inside the hunk; only a
        // "+++ " line under it makes a real file header.
        let text = "--- a/notes.diff\n+++ b/notes.diff\n@@ -1,2 +1,2 @@\n--- a/x\n-++ b/x\n+--- a/y\n+++++ b/y\n";
        assert_eq!(files_in(text), vec!["notes.diff".to_string()]);
        let one = picks(text, &["notes.diff@1".to_string()]).unwrap();
        assert_eq!(only(text, &one), text, "all of it is that one change");
    }

    #[test]
    fn a_removed_and_an_added_line_that_read_like_headers_stay_lines() {
        // "-- old" removed and "++ new" added, with no context after them (a
        // patch made with -U0), then the file's next change: the counts end
        // exactly on those two lines, so they are its lines, not a new file.
        let text = "--- a/q.sql\n+++ b/q.sql\n@@ -3 +3 @@\n--- old\n+++ new\n@@ -9 +9 @@\n-a\n+b\n";
        assert_eq!(files_in(text), vec!["q.sql".to_string()]);
        let two = picks(text, &["q.sql@2".to_string()]).unwrap();
        assert_eq!(only(text, &two), "--- a/q.sql\n+++ b/q.sql\n@@ -9 +9 @@\n-a\n+b\n");
        // In the middle of a hunk the pair isn't followed by @@, so it never
        // was a header.
        let mid = "--- a/q.sql\n+++ b/q.sql\n@@ -1,2 +1,2 @@\n--- old\n+++ new\n keep\n";
        assert_eq!(files_in(mid), vec!["q.sql".to_string()]);
        // A plain diff of two files (no "diff --git" lines) still splits.
        let two_files = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-c\n+d\n";
        assert_eq!(files_in(two_files), vec!["x".to_string(), "y".to_string()]);
        let y = picks(two_files, &["y".to_string()]).unwrap();
        assert_eq!(only(two_files, &y), "--- a/y\n+++ b/y\n@@ -1 +1 @@\n-c\n+d\n");
    }

    #[test]
    fn a_place_with_an_answer_becomes_a_patch() {
        let dir = tempdir();
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let place = Place { file: "a.txt".into(), first: 2, last: 2, code: "two".into(),
            replace_with: Some("TWO\nand a half".into()), note: None };
        let p = of(&dir, &Message::Code { places: vec![place] }).unwrap();
        
        assert_eq!(p, "--- a/a.txt\n+++ b/a.txt\n@@ -2,1 +2,2 @@\n-two\n+TWO\n+and a half\n", "{}", p);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_empty_answer_takes_the_lines_out() {
        let dir = tempdir();
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let place = Place { file: "a.txt".into(), first: 1, last: 2, code: "one\ntwo".into(),
            replace_with: Some(String::new()), note: None };
        let p = of(&dir, &Message::Code { places: vec![place] }).unwrap();
        assert_eq!(p, "--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,0 @@\n-one\n-two\n", "{}", p);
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
        // It points at the lines; it isn't a change, so there is no patch,
        // and apply's refusal says what an answer looks like.
        assert_eq!(of(&dir, &Message::Code { places: vec![place.clone()] }).unwrap(), "");
        let e = nothing_in(&[place]);
        assert!(e.message.contains("nothing to put in a.txt lines 1-1"), "{}", e.message);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn finds_a_places_code_where_it_is_now() {
        let lines = ["a", "b", "c", "b", "d"];
        let at = |first: u32, last: u32, code: &str| {
            find(&lines, &Place { file: "x".into(), first, last, code: code.into(), replace_with: None, note: None })
        };
        assert_eq!(at(3, 3, "c"), Found::Here(3, 3));
        assert_eq!(at(1, 1, "c"), Found::Moved(3, 3), "moved");
        assert_eq!(at(1, 2, "c\nb"), Found::Moved(3, 4), "a block moves as one");
        assert_eq!(at(1, 1, "b"), Found::Twice(2), "in two places now");
        assert_eq!(at(1, 1, "zzz"), Found::Gone);
        assert_eq!(at(2, 2, ""), Found::Here(2, 2), "no code: its numbers say");
        // Code longer than the whole file isn't there (and doesn't panic).
        assert_eq!(at(1, 6, "a\nb\nc\nb\nd\ne"), Found::Gone);
        assert_eq!(at(9, 9, "a\nb\nc\nb\nd\ne\nf"), Found::Gone);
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
        assert!(p.contains("@@ -4,1 +4,1 @@"), "{}", p);
        assert!(p.contains("-two\n+TWO\n"), "{}", p);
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
        assert!(p.contains("@@ -3,2 +3,2 @@"), "{}", p);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_message_with_no_code_in_it_changes_the_lines_it_names() {
        let dir = dir_with("one\ntwo\nthree\n");
        let p = of(&dir, &place(2, 2, "", "TWO")).unwrap();
        assert!(p.contains("@@ -2,1 +2,1 @@\n-two\n+TWO\n"), "{}", p);
        std::fs::remove_dir_all(&dir).ok();
    }
}
