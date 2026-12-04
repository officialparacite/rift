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

/// A message turned into the patch it would apply. A place with
/// `replace_with` says "put this in place of those lines"; a message with a
/// diff carries its patch already. Nothing is written: `files_in` says which
/// files the patch names.
///
/// Each file is written once, with all of its places in it top to bottom, as
/// git writes a file with several changes: a later change's new line numbers
/// count the lines the ones above it added or took out, so git apply finds
/// every one exactly where it is. Two places that share a line are refused:
/// there is no telling which answer wins.
pub fn of(root: &Path, message: &Message) -> Result<String> {
    match message {
        Message::Change { diff, .. } => {
            Ok(if diff.ends_with('\n') { diff.clone() } else { format!("{diff}\n") })
        }
        Message::Code { places } => {
            // The files in the order the message first names them.
            let mut files: Vec<(&str, Vec<Swap>)> = Vec::new();
            for place in places {
                // A place with no answer points at some lines (and may say
                // something about them in its note): it changes nothing. An
                // answer is `replace_with`, or the code edited in place when
                // the message's detail says what the lines were.
                let Some(new) = place.answer() else { continue };
                let swap = swap(root, place, new)?;
                match files.iter_mut().find(|(file, _)| *file == place.file) {
                    Some((_, list)) => list.push(swap),
                    None => files.push((&place.file, vec![swap])),
                }
            }
            let mut text = String::new();
            for (file, mut swaps) in files {
                swaps.sort_by_key(|s| s.first);
                if let Some(w) = swaps.windows(2).find(|w| w[1].first <= w[0].last) {
                    return Err(Error::new(
                        Code::BadMessage,
                        format!(
                            "two places in {file} share lines: {}-{} and {}-{}",
                            w[0].first, w[0].last, w[1].first, w[1].last
                        ),
                    )
                    .help("send those lines as one place, with one answer"));
                }
                text.push_str(&section(file, &swaps));
            }
            Ok(text)
        }
    }
}

/// One place's lines as the file has them now (each with its own line
/// ending, the last one maybe with none), and the lines to put there.
#[derive(Debug)]
struct Swap {
    first: usize,
    last: usize,
    old: Vec<String>,
    new: Vec<String>,
}

/// One file's part of a patch: its header, then a change for each place.
/// A line keeps the ending the file has ("\r\n" in a file written that way),
/// and a file whose last line has no newline keeps it that way, which git
/// marks with its "\ No newline at end of file" note.
fn section(file: &str, swaps: &[Swap]) -> String {
    let (a, b) = (quoted("a/", file), quoted("b/", file));
    let mut out = format!("diff --git {a} {b}\n--- {a}\n+++ {b}\n");
    let mut shift: isize = 0;
    for s in swaps {
        let at = s.first as isize + shift;
        out.push_str(&format!("@@ -{},{} +{},{} @@\n", s.first, s.old.len(), at, s.new.len()));
        for (sign, lines) in [('-', &s.old), ('+', &s.new)] {
            for line in lines {
                out.push(sign);
                out.push_str(line);
                if !line.ends_with('\n') {
                    out.push_str("\n\\ No newline at end of file\n");
                }
            }
        }
        shift += s.new.len() as isize - s.old.len() as isize;
    }
    out
}

/// A path as git writes it in a patch: `a/src/x.rs`, or in quotes with C
/// escapes when it has a character a patch line can't carry as it is (a
/// tab, a newline, a quote, a backslash), which git apply reads back.
pub(crate) fn quoted(side: &str, path: &str) -> String {
    if !path.chars().any(|c| c == '"' || c == '\\' || c.is_control()) {
        return format!("{side}{path}");
    }
    let mut out = format!("\"{side}");
    for c in path.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => {
                let mut buf = [0u8; 4];
                for byte in c.encode_utf8(&mut buf).bytes() {
                    out.push_str(&format!("\\{byte:03o}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A name git wrote in quotes, read back: what was inside the quotes, and
/// the text after them. None when TEXT doesn't start with a quoted name.
fn unquote(text: &str) -> Option<(String, &str)> {
    let rest = text.strip_prefix('"')?;
    let mut bytes: Vec<u8> = Vec::new();
    let mut chars = rest.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((String::from_utf8_lossy(&bytes).into_owned(), &rest[i + 1..])),
            '\\' => {
                let (_, e) = chars.next()?;
                let byte = match e {
                    'a' => 7,
                    'b' => 8,
                    't' => b'\t',
                    'n' => b'\n',
                    'v' => 11,
                    'f' => 12,
                    'r' => b'\r',
                    '"' => b'"',
                    '\\' => b'\\',
                    '0'..='3' => {
                        let (_, d2) = chars.next()?;
                        let (_, d3) = chars.next()?;
                        u8::from_str_radix(&format!("{e}{d2}{d3}"), 8).ok()?
                    }
                    _ => return None,
                };
                bytes.push(byte);
            }
            c => {
                let mut buf = [0u8; 4];
                bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    None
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
    let original = place.original();
    let want = if original.is_empty() { Vec::new() } else { split(&original) };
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

/// Where a place's lines are in its file now, as the file has them, and the
/// code to put there, written the way the file writes its lines.
fn swap(root: &Path, place: &Place, new: &str) -> Result<Swap> {
    let text = read_place(root, &place.file)?;
    let lines: Vec<&str> = split(&text);
    // The same lines with their endings, for the patch: git only takes away
    // a line that is exactly what the file has.
    let raw: Vec<&str> = text.split_inclusive('\n').collect();
    // Past the file's end, a place with code may still have moved up (it's
    // found by its text below); one with none has only its numbers.
    if place.original().is_empty() && place.first as usize > lines.len() {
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
    let old: Vec<String> = raw[first - 1..last].iter().map(|l| l.to_string()).collect();
    // The code a message carries may be written with or without a last
    // newline, and an empty replacement deletes the lines. Its lines end the
    // way the lines it replaces do ("\r\n" in a file written that way); the
    // file's last line, when it has no newline, still has none after.
    let crlf = raw[first - 1..last]
        .iter()
        .chain(raw.iter())
        .find(|l| l.ends_with('\n'))
        .map(|l| l.ends_with("\r\n"))
        .unwrap_or(false);
    let open_end = last == raw.len() && !text.ends_with('\n');
    let added: Vec<&str> = if new.is_empty() { Vec::new() } else { split(new) };
    let count = added.len();
    let new: Vec<String> = added
        .iter()
        .enumerate()
        .map(|(i, line)| match (i + 1 == count && open_end, crlf) {
            (true, _) => line.to_string(),
            (false, true) => format!("{line}\r\n"),
            (false, false) => format!("{line}\n"),
        })
        .collect();
    Ok(Swap { first, last, old, new })
}

/// Lines without the trailing empty piece a last newline leaves: "a\nb\n"
/// and "a\nb" are both two lines, "\n" is one empty line and "" is none.
pub fn split(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    body.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect()
}

/// The path a `--- a/x` or `+++ b/x` line names, or None when it is
/// /dev/null (a file added or deleted has one of those). A name git quoted
/// (it has a tab, a quote or a backslash in it) is read back from its quotes.
fn side_path(line: &str) -> Option<String> {
    let (rest, pre) = if let Some(r) = line.strip_prefix("--- ") {
        (r, "a/")
    } else if let Some(r) = line.strip_prefix("+++ ") {
        (r, "b/")
    } else {
        return None;
    };
    let path = match unquote(rest) {
        Some((name, _)) => name,
        None => rest.split('\t').next().unwrap_or("").trim().to_string(),
    };
    let path = path.strip_prefix(pre).unwrap_or(&path);
    if path.is_empty() || path == "/dev/null" {
        None
    } else {
        Some(path.to_string())
    }
}

/// The name a `diff --git a/x b/y` line gives its file: y, the name it ends
/// up with. git quotes a name with a tab, a quote or a backslash in it, but
/// not one with a space, so `a/x y b/x y` is read by its two halves naming
/// the same file, and a rename by its last ` b/`.
fn git_name(rest: &str) -> String {
    let rest = rest.trim_end_matches(['\n', '\r']);
    let strip = |name: &str| name.strip_prefix("b/").unwrap_or(name).to_string();
    if let Some((_, after)) = unquote(rest) {
        let second = after.trim_start();
        return match unquote(second) {
            Some((name, _)) => strip(&name),
            None => strip(second),
        };
    }
    if let Some(at) = rest.find(" \"") {
        if let Some((name, tail)) = unquote(&rest[at + 1..]) {
            if tail.trim().is_empty() {
                return strip(&name);
            }
        }
    }
    let half = rest.len() / 2;
    if rest.len() % 2 == 1 && rest.is_char_boundary(half) && rest[half..].starts_with(' ') {
        if let (Some(x), Some(y)) = (rest[..half].strip_prefix("a/"), rest[half + 1..].strip_prefix("b/")) {
            if x == y {
                return y.to_string();
            }
        }
    }
    match rest.rfind(" b/") {
        Some(at) => rest[at + 3..].to_string(),
        None => strip(rest.rsplit(' ').next().unwrap_or("")),
    }
}

/// The paths a unified diff names: one per file, the name it ends up with
/// (so a rename is the new name, a deletion the old one).
pub fn files_in(patch: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    walk(patch, |file, _, _, _| {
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
    walk(patch, |file, nth, _, _| match out.iter_mut().find(|(f, _)| f == file) {
        Some(row) => row.1 = row.1.max(nth),
        None => out.push((file.to_string(), nth)),
    });
    out
}

/// What a line of a patch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// The first line of a file's part: its `diff --git`, or the `--- ` of
    /// a plain diff's header.
    Start,
    /// The rest of a file's header (`index`, `+++ `, `new file mode`, a
    /// binary file's data), or text before the first file.
    Head,
    /// A change's `@@` line.
    Hunk,
    /// A line of a change, or text after the last one, up to the next file.
    Body,
}

/// Walks a patch line by line, saying for each line which file's part it is
/// in, which change of that file (counting from 1 across the whole patch, so
/// a file that comes twice goes on counting; 0 before its first) and what
/// the line is. Headers are found by their shape, so a removed line that
/// reads like one (a diff of a diff) isn't mistaken for a file of its own:
/// `--- ` only starts a file when `+++ ` follows it and a hunk's `@@`
/// follows that. A removed `-- x` and an added `++ y` that end a hunk read
/// exactly like that, so when the hunk's own counts end on those two lines
/// they stay its lines.
fn walk<'a>(patch: &'a str, mut each: impl FnMut(&str, usize, Role, &'a str)) {
    let lines: Vec<&str> = patch.split_inclusive('\n').collect();
    let bare = |i: usize| lines.get(i).map(|l| l.trim_end_matches(['\n', '\r'])).unwrap_or("");
    let mut file = String::new();
    let mut nth = 0usize;
    // In a file's header (before its first @@), and whether that header
    // started with a "diff --git" line, whose own --- and +++ follow it.
    let (mut in_head, mut after_git) = (true, false);
    // What the hunk being read still has to come, by its @@ counts.
    let (mut left_old, mut left_new) = (0u32, 0u32);
    for (i, line) in lines.iter().enumerate() {
        let this = bare(i);
        let header = this.starts_with("--- ")
            && bare(i + 1).starts_with("+++ ")
            && bare(i + 2).starts_with("@@")
            && !(left_old == 1 && left_new == 1);
        let role = if let Some(rest) = this.strip_prefix("diff --git ") {
            // The same file again goes on counting its changes.
            let name = git_name(rest);
            if name != file {
                file = name;
                nth = 0;
            }
            (in_head, after_git) = (true, true);
            (left_old, left_new) = (0, 0);
            Role::Start
        } else if header {
            // The name it ends up with, else the one it had (a deletion).
            let name = side_path(bare(i + 1)).or_else(|| side_path(this));
            // Under its "diff --git" line, this is the same file's header.
            let same = after_git && in_head && name.as_deref().is_none_or(|n| n == file);
            if let Some(name) = name {
                if name != file {
                    file = name;
                    nth = 0;
                }
            }
            (in_head, after_git) = (true, false);
            (left_old, left_new) = (0, 0);
            if same { Role::Head } else { Role::Start }
        } else if this.starts_with("@@ ") {
            nth += 1;
            (in_head, after_git) = (false, false);
            (left_old, left_new) = crate::diff::head(this).map(|h| (h.old_lines, h.new_lines)).unwrap_or((0, 0));
            Role::Hunk
        } else if in_head {
            Role::Head
        } else {
            match this.chars().next() {
                Some('-') => left_old = left_old.saturating_sub(1),
                Some('+') => left_new = left_new.saturating_sub(1),
                // An empty line is an empty line of context, as git reads it.
                Some(' ') | None => {
                    left_old = left_old.saturating_sub(1);
                    left_new = left_new.saturating_sub(1);
                }
                _ => {}
            }
            Role::Body
        };
        each(&file, nth, role, line);
    }
}

/// Only the parts of a patch that `keep` names, so a change can be applied
/// file by file or change by change. git apply takes a patch whole, which is
/// what makes it all or nothing; this is how "leave that one out" is done
/// before it runs. A file's header comes with the first of its changes that
/// is kept (a header with nothing under it isn't a patch), and a file kept
/// whole keeps its header even when it has no changes at all (a rename, a
/// binary file, a new mode).
pub fn only(patch: &str, keep: &Picks) -> String {
    let mut out = String::new();
    let mut head = String::new();
    let mut head_file = String::new();
    // Whether this header went out already, whether it had changes under
    // it, and whether the change being read is kept.
    let (mut shown, mut hunks, mut taking) = (false, false, false);
    let done = |out: &mut String, head: &mut String, file: &str, shown: bool, hunks: bool| {
        if !shown && !hunks && keep.any(file) {
            out.push_str(head);
        }
        head.clear();
    };
    walk(patch, |file, nth, role, line| match role {
        Role::Start => {
            done(&mut out, &mut head, &head_file, shown, hunks);
            head_file = file.to_string();
            head.push_str(line);
            (shown, hunks, taking) = (false, false, false);
        }
        Role::Head => {
            head_file = file.to_string();
            head.push_str(line);
        }
        Role::Hunk => {
            hunks = true;
            taking = keep.wants(file, nth);
            if taking {
                if !shown {
                    out.push_str(&head);
                    shown = true;
                }
                out.push_str(line);
            }
        }
        Role::Body => {
            if taking {
                out.push_str(line);
            }
        }
    });
    done(&mut out, &mut head, &head_file, shown, hunks);
    out
}

/// A patch with each change's @@ counts made to match the lines under it,
/// as Rift reads them (`walk`: a change runs to the next @@, the next file's
/// header or a `diff --git` line), so git applies what Rift showed. git's
/// own `--recount` runs a change on into the next file when no `diff --git`
/// line comes between them (a plain diff of two files). A patch git wrote
/// comes back as it was: counts that already match, with nothing after them
/// but blank lines, git's "\ No newline" note or text that isn't a diff line
/// (a mail's signature), are left alone. An empty line counted as context is
/// written as one (a space and nothing), which is how git reads it anyway.
pub fn recount(patch: &str) -> String {
    let mut rows: Vec<(Role, &str)> = Vec::new();
    walk(patch, |_, _, role, line| rows.push((role, line)));
    let mut out = String::with_capacity(patch.len() + 16);
    let mut i = 0;
    while i < rows.len() {
        let (role, line) = rows[i];
        i += 1;
        if role != Role::Hunk {
            out.push_str(line);
            continue;
        }
        let end = (i..rows.len()).find(|&j| rows[j].0 != Role::Body).unwrap_or(rows.len());
        let body: Vec<&str> = rows[i..end].iter().map(|r| r.1).collect();
        let (head, counted) = counts_for(line, &body);
        out.push_str(&head);
        for (k, l) in body.iter().enumerate() {
            if k < counted && l.trim_end_matches(['\n', '\r']).is_empty() {
                out.push(' ');
            }
            out.push_str(l);
        }
        i = end;
    }
    out
}

/// The @@ line a change should have for BODY (its lines, and whatever
/// follows them up to the next change), and how many of BODY's lines it
/// counts.
fn counts_for(head: &str, body: &[&str]) -> (String, usize) {
    let bare = |l: &str| l.trim_end_matches(['\n', '\r']).to_string();
    let Some(h) = crate::diff::head(&bare(head)) else { return (head.to_string(), 0) };
    let (want_old, want_new) = (h.old_lines, h.new_lines);
    // Read by its own counts first.
    let (mut old, mut new, mut k) = (0u32, 0u32, 0usize);
    let mut fits = true;
    while k < body.len() && (old < want_old || new < want_new) {
        match bare(body[k]).chars().next() {
            Some(' ') | None => (old, new) = (old + 1, new + 1),
            Some('-') => old += 1,
            Some('+') => new += 1,
            Some('\\') => {}
            _ => fits = false,
        }
        if !fits || old > want_old || new > want_new {
            fits = false;
            break;
        }
        k += 1;
    }
    if fits && old == want_old && new == want_new {
        let more = body[k..].iter().map(|l| bare(l)).any(|l| {
            l.starts_with('+') || l.starts_with(' ') || (l.starts_with('-') && l != "-- " && l != "--")
        });
        if !more {
            return (head.to_string(), k);
        }
    }
    // Then by its lines, as git's --recount does: up to the first line that
    // isn't a line of a change, leaving out blank lines just before it.
    let mut lines = body.iter().take_while(|l| matches!(bare(l).chars().next(), Some(' ' | '-' | '+' | '\\') | None)).count();
    while lines > 0 && bare(body[lines - 1]).is_empty() {
        lines -= 1;
    }
    let (old, new) = body[..lines].iter().fold((0u32, 0u32), |(o, n), l| match bare(l).chars().next() {
        Some(' ') | None => (o + 1, n + 1),
        Some('-') => (o + 1, n),
        Some('+') => (o, n + 1),
        _ => (o, n),
    });
    if old == 0 && new == 0 {
        return (head.to_string(), 0);
    }
    (with_counts(head, old, new), lines)
}

/// "@@ -12,3 +12,4 @@ fn x" with other counts: the starts and what follows
/// the second @@ stay as they were.
fn with_counts(head: &str, old: u32, new: u32) -> String {
    let line = head.trim_end_matches(['\n', '\r']);
    let ending = &head[line.len()..];
    let parsed = line.strip_prefix("@@ ").and_then(|rest| {
        let (ranges, tail) = rest.split_once(" @@")?;
        let mut parts = ranges.split_whitespace();
        let a = parts.next()?.strip_prefix('-')?;
        let c = parts.next()?.strip_prefix('+')?;
        let start = |s: &str| s.split(',').next().unwrap_or(s).to_string();
        Some(format!("@@ -{},{old} +{},{new} @@{tail}", start(a), start(c)))
    });
    match parsed {
        Some(text) => format!("{text}{ending}"),
        None => head.to_string(),
    }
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
    // Counted by Rift, not by git's --recount: a patch whose @@ counts are
    // off (an agent wrote them by hand) still lands, since the lines
    // themselves say what they are, and a plain diff of two files stays two.
    let file = write_temp(&recount(patch))?;
    let mut args: Vec<String> = vec!["apply".into()];
    if check {
        args.push("--check".into());
    }
    if reverse {
        args.push("--reverse".into());
    }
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
    let name = format!("patch-{}.diff", unique());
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

/// A name no other file of this run has: the process, the time, and a
/// count, so two made in the same microsecond (two threads) still differ.
pub(crate) fn unique() -> String {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{}-{n}", std::process::id(), now())
}

/// Keeps a patch, so the change it made can be undone. The path comes back.
pub fn remember(patch: &str) -> Result<PathBuf> {
    let dir = keep_dir()?;
    let file = dir.join(format!("undo-{}.diff", unique()));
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
            replace_with: Some("TWO\nand a half".into()), note: None, detail: None };
        let p = of(&dir, &Message::Code { places: vec![place] }).unwrap();

        assert_eq!(p, "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -2,1 +2,2 @@\n-two\n+TWO\n+and a half\n", "{}", p);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_empty_answer_takes_the_lines_out() {
        let dir = tempdir();
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let place = Place { file: "a.txt".into(), first: 1, last: 2, code: "one\ntwo".into(),
            replace_with: Some(String::new()), note: None, detail: None };
        let p = of(&dir, &Message::Code { places: vec![place] }).unwrap();
        assert_eq!(p, "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,0 @@\n-one\n-two\n", "{}", p);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_place_past_the_end_of_the_file_says_so() {
        let dir = tempdir();
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        let place = Place { file: "a.txt".into(), first: 9, last: 9, code: String::new(),
            replace_with: Some("x".into()), note: None, detail: None };
        let e = of(&dir, &Message::Code { places: vec![place] }).unwrap_err();
        assert_eq!(e.code, Code::BadMessage);
        assert!(e.message.contains("has 1 lines"), "{}", e.message);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_code_message_with_no_answer_in_it_is_not_a_change() {
        let dir = tempdir();
        let place = Place { file: "a.txt".into(), first: 1, last: 1, code: "one".into(), replace_with: None, note: None, detail: None };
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
            find(&lines, &Place { file: "x".into(), first, last, code: code.into(), replace_with: None, note: None, detail: None })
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
        let dir = Path::new(&base).join(format!("rift-test-{}", unique()));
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
        let dir = Path::new(&base).join(format!("rift-moved-{}", unique()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), text).unwrap();
        dir
    }
    fn place(first: u32, last: u32, code: &str, new: &str) -> Message {
        Message::Code {
            places: vec![Place { file: "a.txt".into(), first, last, code: code.into(),
                replace_with: Some(new.into()), note: None, detail: None }],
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
    fn code_that_moved_up_past_the_files_old_end_is_found_too() {
        // The message says line 5, but the file has only 2 lines now: its
        // code is found by its text, as anywhere else.
        let dir = dir_with("x\ny\n");
        let p = of(&dir, &place(5, 5, "y", "Y")).unwrap();
        assert!(p.contains("@@ -2,1 +2,1 @@\n-y\n+Y\n"), "{}", p);
        // With no code to find it by, only its numbers say: it isn't there.
        let e = of(&dir, &place(5, 5, "", "Y")).unwrap_err();
        assert_eq!(e.code, Code::BadMessage);
        assert!(e.message.contains("has 2 lines, so line 5 isn't there"), "{}", e.message);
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

#[cfg(test)]
mod many {
    use super::*;
    use crate::proto::{Message, Place};

    fn dir_with(files: &[(&str, &str)]) -> PathBuf {
        let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        let dir = Path::new(&base).join(format!("rift-many-{}", unique()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, text) in files {
            std::fs::write(dir.join(name), text).unwrap();
        }
        dir
    }
    fn at(file: &str, first: u32, last: u32, code: &str, new: &str) -> Place {
        Place { file: file.into(), first, last, code: code.into(), replace_with: Some(new.into()), note: None, detail: None }
    }
    fn thirty() -> String {
        (1..=30).map(|i| format!("line {i}\n")).collect()
    }
    /// The message made into a patch and applied in DIR (git apply works in
    /// a folder that isn't a repository), then FILE as it is after.
    fn applied(dir: &Path, places: Vec<Place>, file: &str) -> String {
        let p = of(dir, &Message::Code { places }).unwrap();
        apply(dir, &p, false, false).unwrap_or_else(|e| panic!("{}: {p}", e.message));
        std::fs::read_to_string(dir.join(file)).unwrap()
    }

    #[test]
    fn two_places_in_one_file_are_one_part_counted_top_to_bottom() {
        let dir = dir_with(&[("f.txt", &thirty())]);
        // Named bottom first: the patch has them top to bottom, and the
        // second one's new lines count the line the first one added.
        let places = vec![at("f.txt", 29, 29, "line 29", "Y"), at("f.txt", 2, 2, "line 2", "X\nX and a half")];
        let p = of(&dir, &Message::Code { places: places.clone() }).unwrap();
        assert_eq!(
            p,
            "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n\
             @@ -2,1 +2,2 @@\n-line 2\n+X\n+X and a half\n@@ -29,1 +30,1 @@\n-line 29\n+Y\n"
        );
        assert_eq!(files_in(&p), vec!["f.txt".to_string()]);
        let now = applied(&dir, places, "f.txt");
        let lines: Vec<&str> = now.lines().collect();
        assert_eq!((lines.len(), lines[1], lines[2], lines[29]), (31, "X", "X and a half", "Y"), "{now}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn places_side_by_side_and_one_that_takes_lines_out() {
        let dir = dir_with(&[("f.txt", &thirty())]);
        let places = vec![
            at("f.txt", 3, 3, "line 3", "C"),
            at("f.txt", 4, 5, "line 4\nline 5", ""),
            at("f.txt", 6, 6, "line 6", "F\nF2\nF3"),
        ];
        let now = applied(&dir, places, "f.txt");
        let want: String = (1..=30)
            .flat_map(|i| match i {
                3 => vec!["C".to_string()],
                4 | 5 => vec![],
                6 => vec!["F".into(), "F2".into(), "F3".into()],
                i => vec![format!("line {i}")],
            })
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(now, want);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn places_in_two_files_are_two_parts_in_the_order_they_came() {
        let dir = dir_with(&[("b.txt", "one\ntwo\n"), ("a.txt", "uno\ndos\n")]);
        let places = vec![at("b.txt", 2, 2, "two", "TWO"), at("a.txt", 1, 1, "uno", "UNO"), at("b.txt", 1, 1, "one", "ONE")];
        let p = of(&dir, &Message::Code { places: places.clone() }).unwrap();
        assert_eq!(files_in(&p), vec!["b.txt".to_string(), "a.txt".to_string()]);
        assert_eq!(p.matches("diff --git").count(), 2, "{p}");
        assert_eq!(applied(&dir, places, "b.txt"), "ONE\nTWO\n");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "UNO\ndos\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn places_that_share_a_line_are_refused() {
        let dir = dir_with(&[("f.txt", &thirty())]);
        let two = vec![at("f.txt", 2, 4, "line 2\nline 3\nline 4", "A"), at("f.txt", 4, 5, "line 4\nline 5", "B")];
        let e = of(&dir, &Message::Code { places: two }).unwrap_err();
        assert_eq!(e.code, Code::BadMessage);
        assert_eq!(e.message, "two places in f.txt share lines: 2-4 and 4-5");
        assert!(e.help.unwrap().contains("as one place"));
        // The same lines twice, too.
        let same = vec![at("f.txt", 7, 7, "line 7", "A"), at("f.txt", 7, 7, "line 7", "B")];
        assert!(of(&dir, &Message::Code { places: same }).is_err());
        // A place with no answer only points: it shares nothing.
        let mut pointing = at("f.txt", 7, 7, "line 7", "");
        pointing.replace_with = None;
        let fine = vec![at("f.txt", 7, 7, "line 7", "A"), pointing];
        assert!(of(&dir, &Message::Code { places: fine }).is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_file_without_a_last_newline_keeps_it_that_way() {
        let dir = dir_with(&[("f.txt", "one\ntwo\nthree")]);
        let p = of(&dir, &Message::Code { places: vec![at("f.txt", 3, 3, "three", "THREE\nFOUR")] }).unwrap();
        assert!(p.ends_with("-three\n\\ No newline at end of file\n+THREE\n+FOUR\n\\ No newline at end of file\n"), "{p}");
        assert_eq!(applied(&dir, vec![at("f.txt", 3, 3, "three", "THREE\nFOUR")], "f.txt"), "one\ntwo\nTHREE\nFOUR");
        // A line above the last one: the end stays as it was.
        assert_eq!(applied(&dir, vec![at("f.txt", 1, 1, "one", "ONE")], "f.txt"), "ONE\ntwo\nTHREE\nFOUR");
        // The last line taken out: the one before it is the last now.
        assert_eq!(applied(&dir, vec![at("f.txt", 4, 4, "FOUR", "")], "f.txt"), "ONE\ntwo\nTHREE\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_file_written_with_crlf_keeps_its_line_endings() {
        let dir = dir_with(&[("w.txt", "one\r\ntwo\r\nthree\r\n")]);
        let now = applied(&dir, vec![at("w.txt", 2, 2, "two", "TWO\nand a half")], "w.txt");
        assert_eq!(now, "one\r\nTWO\r\nand a half\r\nthree\r\n");
        // Code pasted with its own \r\n is written the file's way too.
        let now = applied(&dir, vec![at("w.txt", 1, 1, "one", "ONE\r\n")], "w.txt");
        assert_eq!(now, "ONE\r\nTWO\r\nand a half\r\nthree\r\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_crlf_file_with_no_last_newline_keeps_both() {
        // Its last line has no ending to copy, so the file's other lines say
        // how the new ones end, and the last one still has none.
        let dir = dir_with(&[("w.txt", "one\r\ntwo\r\nthree")]);
        let now = applied(&dir, vec![at("w.txt", 3, 3, "three", "THREE\nFOUR")], "w.txt");
        assert_eq!(now, "one\r\ntwo\r\nTHREE\r\nFOUR");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_odd_name_is_quoted_and_read_back() {
        for name in ["x y.txt", "tab\there.txt", "quote\"d.txt", "back\\slash.txt", "na\u{ef}ve.txt", "bell\u{7}.txt"] {
            let dir = dir_with(&[(name, "one\ntwo\n")]);
            let p = of(&dir, &Message::Code { places: vec![at(name, 2, 2, "two", "TWO")] }).unwrap();
            assert_eq!(files_in(&p), vec![name.to_string()], "{p}");
            assert_eq!(applied(&dir, vec![at(name, 2, 2, "two", "TWO")], name), "one\nTWO\n", "{name}");
            std::fs::remove_dir_all(&dir).ok();
        }
        assert_eq!(quoted("a/", "plain/x.rs"), "a/plain/x.rs");
        assert_eq!(quoted("b/", "t\tq\"b\\"), "\"b/t\\tq\\\"b\\\\\"");
        assert_eq!(quoted("a/", "\u{1}"), "\"a/\\001\"");
        assert_eq!(unquote("\"a/\\303\\257\\t\" rest"), Some(("a/\u{ef}\t".to_string(), " rest")));
        assert_eq!(unquote("plain"), None);
        assert_eq!(unquote("\"never closed"), None);
    }

    #[test]
    fn a_diff_git_line_names_its_file_with_spaces_renames_and_quotes() {
        assert_eq!(git_name("a/x.rs b/x.rs"), "x.rs");
        assert_eq!(git_name("a/my file.rs b/my file.rs"), "my file.rs");
        assert_eq!(git_name("a/old b/new"), "new");
        assert_eq!(git_name("a/old name b/new name"), "new name");
        assert_eq!(git_name("\"a/t\\tb\" \"b/t\\tb\""), "t\tb");
        assert_eq!(git_name("a/x \"b/q\\\"\""), "q\"");
        // A folder whose name ends in " b" puts " b/" inside the path: the two
        // halves naming one file still say which, as git's own diff has it.
        assert_eq!(git_name("a/my b/file.txt b/my b/file.txt"), "my b/file.txt");
        let spaced = "diff --git a/my b/file.txt b/my b/file.txt\n--- a/my b/file.txt\t\n+++ b/my b/file.txt\t\n@@ -1 +1 @@\n-x\n+y\n";
        assert_eq!(files_in(spaced), vec!["my b/file.txt".to_string()]);
        // A binary file with a space in its name has no --- or +++ to say it.
        let bin = "diff --git a/my img.png b/my img.png\nindex 1..2 100644\nBinary files a/my img.png and b/my img.png differ\n";
        assert_eq!(files_in(bin), vec!["my img.png".to_string()]);
        assert_eq!(only(bin, &picks(bin, &["my img.png".to_string()]).unwrap()), bin, "kept whole, header and all");
    }

    #[test]
    fn a_file_that_comes_twice_goes_on_counting_its_changes() {
        let twice = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+A\n\
                     diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -9 +9 @@\n-i\n+I\n";
        assert_eq!(hunk_counts(twice), vec![("f".to_string(), 2)]);
        let pick = |raw: &str| only(twice, &picks(twice, &[raw.to_string()]).unwrap());
        assert_eq!(pick("f@1"), "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+A\n", "no header left hanging");
        assert_eq!(pick("f@2"), "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -9 +9 @@\n-i\n+I\n", "its own header");
        assert_eq!(pick("f"), twice);
        // Text before the first file (a mail's head) is never kept on its own.
        let mail = format!("From x\nSubject: y\n\n{twice}");
        assert_eq!(only(&mail, &picks(&mail, &["f@2".to_string()]).unwrap()), pick("f@2"));
    }

    #[test]
    fn recount_leaves_a_patch_git_wrote_as_it_was() {
        let git = "From 1 Mon Sep 17 00:00:00 2001\nSubject: x\n\n---\n a | 2 +-\n\n\
                   diff --git a/a b/a\nindex 1..2 100644\n--- a/a\n+++ b/a\n@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n\
                   \\ No newline at end of file\n-- \n2.39.0\n\n";
        assert_eq!(recount(git), git);
        // A signature whose trailing space was trimmed away (some mailers do)
        // is still a signature, not a removed line.
        let trimmed = git.replace("\n-- \n", "\n--\n");
        assert!(trimmed.contains("\n--\n2.39.0\n"), "{trimmed}");
        assert_eq!(recount(&trimmed), trimmed);
        let plain = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-c\n+d\n\n";
        assert_eq!(recount(plain), plain, "a blank line at the end is nobody's line");
        let deep = "--- a/notes.diff\n+++ b/notes.diff\n@@ -1,2 +1,2 @@\n--- a/x\n-++ b/x\n+--- a/y\n+++++ b/y\n";
        assert_eq!(recount(deep), deep);
    }

    #[test]
    fn recount_fixes_counts_written_by_hand_file_by_file() {
        // Too few, then too many, in a plain diff of two files: git's own
        // --recount would run the first change on into the second file.
        let hand = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n-b\n+c\n--- a/y\n+++ b/y\n@@ -4,9 +4,9 @@\n k\n-l\n+L\n";
        let fixed = recount(hand);
        assert_eq!(fixed, "--- a/x\n+++ b/x\n@@ -1,2 +1,1 @@\n-a\n-b\n+c\n--- a/y\n+++ b/y\n@@ -4,2 +4,2 @@\n k\n-l\n+L\n");
        assert_eq!(recount(&fixed), fixed, "counting twice changes nothing");
        assert_eq!(files_in(&fixed), vec!["x".to_string(), "y".to_string()]);
        // An empty line in a change is an empty line of context.
        assert_eq!(recount("--- a/z\n+++ b/z\n@@ -1 +1 @@\n a\n\n-b\n+B\n"), "--- a/z\n+++ b/z\n@@ -1,3 +1,3 @@\n a\n \n-b\n+B\n");
        // Text after the lines is left out of the count, blank lines before it too.
        assert_eq!(recount("@@ -1 +1 @@\n-a\n-b\n+c\n\nThat's all.\n"), "@@ -1,2 +1,1 @@\n-a\n-b\n+c\n\nThat's all.\n");
    }

    #[test]
    fn recount_lets_a_plain_two_file_diff_land_whole() {
        let dir = dir_with(&[("x", "a\n"), ("y", "c\n")]);
        let plain = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-c\n+d\n";
        apply(&dir, plain, false, false).unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(std::fs::read_to_string(dir.join("x")).unwrap(), "b\n");
        assert_eq!(std::fs::read_to_string(dir.join("y")).unwrap(), "d\n");
        apply(&dir, plain, true, false).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("y")).unwrap(), "c\n", "and back");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn lines_that_read_the_same_everywhere_change_exactly_where_named() {
        // Every line is "}", so git can't find a place by its text: the
        // numbers alone have to be right, the second's counting the first's.
        let dir = dir_with(&[("f.txt", &"}\n".repeat(10))]);
        let places = vec![at("f.txt", 3, 3, "}", "A\nA2"), at("f.txt", 5, 6, "}\n}", ""), at("f.txt", 8, 8, "}", "B")];
        let now = applied(&dir, places, "f.txt");
        assert_eq!(now, "}\n}\nA\nA2\n}\n}\nB\n}\n}\n", "{now}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_code_edited_in_place_is_the_answer_when_the_detail_says_what_it_was() {
        use crate::proto::Detail;
        let dir = dir_with(&[("f.txt", "one\ntwo\nthree\n")]);
        let line = |kind: &str, old: Option<u32>, new: Option<u32>, text: &str| Detail {
            kind: kind.into(), old, new, text: text.into(), reviewed: None,
        };
        let detail = vec![line("removed", Some(2), None, "old two"), line("added", None, Some(2), "two"), line("same", Some(3), Some(3), "three")];
        let place = |code: &str| Place {
            file: "f.txt".into(), first: 2, last: 3, code: code.into(), replace_with: None, note: None, detail: Some(detail.clone()),
        };
        // The code as the detail has it (without the removed line): it points.
        assert_eq!(of(&dir, &Message::Code { places: vec![place("two\nthree")] }).unwrap(), "");
        // Edited: the kept lines go out, the edited ones come in.
        let p = of(&dir, &Message::Code { places: vec![place("TWO\nthree")] }).unwrap();
        assert_eq!(p, "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -2,2 +2,2 @@\n-two\n-three\n+TWO\n+three\n");
        assert_eq!(applied(&dir, vec![place("TWO\nthree")], "f.txt"), "one\nTWO\nthree\n");
        // (And now that they changed, the same message is refused.)
        assert_eq!(of(&dir, &Message::Code { places: vec![place("TWO\nthree")] }).unwrap_err().code, Code::ApplyFailed);
        // Emptied: the lines go.
        std::fs::write(dir.join("f.txt"), "one\ntwo\nthree\n").unwrap();
        assert_eq!(applied(&dir, vec![place("")], "f.txt"), "one\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_edited_code_is_found_by_the_details_lines_when_they_moved_and_refused_when_they_changed() {
        use crate::proto::Detail;
        let line = |kind: &str, old: Option<u32>, new: Option<u32>, text: &str| Detail {
            kind: kind.into(), old, new, text: text.into(), reviewed: None,
        };
        let detail = vec![line("added", None, Some(1), "two")];
        let place = Place { file: "a.txt".into(), first: 1, last: 1, code: "TWO".into(), replace_with: None, note: None, detail: Some(detail) };
        // Moved down two lines: found by the detail's text, not by the edited code.
        let dir = dir_with(&[("a.txt", "x\ny\ntwo\n")]);
        let p = of(&dir, &Message::Code { places: vec![place.clone()] }).unwrap();
        assert!(p.contains("@@ -3,1 +3,1 @@\n-two\n+TWO\n"), "{p}");
        std::fs::remove_dir_all(&dir).ok();
        // Gone: refused.
        let dir = dir_with(&[("a.txt", "x\ny\nz\n")]);
        let e = of(&dir, &Message::Code { places: vec![place] }).unwrap_err();
        assert_eq!(e.code, Code::ApplyFailed);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn split_counts_an_empty_line() {
        assert_eq!(split(""), Vec::<&str>::new());
        assert_eq!(split("\n"), vec![""]);
        assert_eq!(split("a\r\nb"), vec!["a", "b"]);
        assert_eq!(split("a\n\n"), vec!["a", ""]);
    }
}
