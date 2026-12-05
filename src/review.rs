//! Reviewed is staged.
//!
//! What you've reviewed is what's in git's index: `m` stages the lines (or the
//! file), `m` again unstages them, and lazygit, `git add -p` or anything else
//! that stages counts as reviewed too. So nothing of Rift's own is kept: "what's
//! left to review" is exactly `git diff` (the index against the files), and
//! "everything not committed" is the last commit against the files, each changed
//! line reviewed when the index already has it.
//!
//! Three diffs say it all, read with no context (`-U0`) so their hunks are
//! exactly the changed lines:
//!   C, the last commit against the files: what the panel shows;
//!   A, the last commit against the index: what's reviewed;
//!   B, the index against the files: what's left.
//! A line C removes is reviewed when A removes it too; a line C adds is
//! reviewed unless B adds it.
//!
//! Staging some lines writes the index's new text for that file as a blob and
//! points the index at it (git hash-object, git update-index), so no patch can
//! fail to apply. Throwing lines away writes the file the same way. Every
//! change keeps what it replaced, so `rift undo` puts it back, and refuses
//! when the file or the index moved on since.
use crate::err::{Code, Error, Result};
use crate::run::{git, git_input, git_write, need, Batch};
use crate::scan::{File, Repo, Source};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- reading -U0 diffs

/// Lines of one side of a diff, as (first, count) runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ranges(pub Vec<(u32, u32)>);

impl Ranges {
    pub fn has(&self, n: u32) -> bool {
        self.0.iter().any(|&(a, c)| n >= a && n < a + c)
    }
    pub fn len(&self) -> u32 {
        self.0.iter().map(|&(_, c)| c).sum()
    }
    /// How many lines are in both.
    pub fn overlap(&self, other: &Ranges) -> u32 {
        let mut n = 0;
        for &(a, c) in &self.0 {
            for &(b, d) in &other.0 {
                let lo = a.max(b);
                let hi = (a + c).min(b + d);
                if hi > lo {
                    n += hi - lo;
                }
            }
        }
        n
    }
}

/// One line of a hunk, its text as bytes (a file that isn't UTF-8, or has
/// CRLF line ends, keeps them exactly).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLine {
    pub kind: u8,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: Vec<u8>,
    /// Followed by git's "\ No newline at end of file".
    pub last: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Raw {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<RawLine>,
}

/// One file of a diff: its hunks, and the lines it removes and adds.
#[derive(Debug, Clone, Default)]
pub struct Sides {
    pub del: Ranges,
    pub add: Ranges,
    pub hunks: Vec<Raw>,
}

/// A diff git wrote with `--src-prefix=a/ --dst-prefix=b/`, by file (the new
/// path, or the old one for a file the diff deletes). A hunk's lines run as
/// far as its counts say, so a removed line that reads `-- x` is a line, not
/// the next file's header.
pub fn read(diff: &[u8]) -> HashMap<String, Sides> {
    let mut out: HashMap<String, Sides> = HashMap::new();
    let mut old_path: Option<String> = None;
    let mut path: Option<String> = None;
    let (mut ro, mut rn) = (0u32, 0u32);
    let (mut o, mut n) = (0u32, 0u32);
    let mut lines = diff.split(|&b| b == b'\n').peekable();
    while let Some(line) = lines.next() {
        if ro > 0 || rn > 0 {
            let Some(&kind) = line.first() else { ro = 0; rn = 0; continue };
            let Some(key) = path.clone() else { ro = 0; rn = 0; continue };
            let text = line[1..].to_vec();
            let side = out.entry(key).or_default();
            let h = side.hunks.last_mut().expect("a hunk is open");
            match kind {
                b'-' if ro > 0 => {
                    h.lines.push(RawLine { kind, old: Some(o), new: None, text, last: false });
                    o += 1;
                    ro -= 1;
                }
                b'+' if rn > 0 => {
                    h.lines.push(RawLine { kind, old: None, new: Some(n), text, last: false });
                    n += 1;
                    rn -= 1;
                }
                b' ' if ro > 0 && rn > 0 => {
                    h.lines.push(RawLine { kind, old: Some(o), new: Some(n), text, last: false });
                    o += 1;
                    n += 1;
                    ro -= 1;
                    rn -= 1;
                }
                b'\\' => {
                    if let Some(l) = h.lines.last_mut() {
                        l.last = true;
                    }
                }
                _ => {
                    ro = 0;
                    rn = 0;
                }
            }
            // The note on the hunk's last line comes after its counts ran out.
            if ro == 0 && rn == 0 && lines.peek().is_some_and(|l| l.first() == Some(&b'\\')) {
                lines.next();
                if let Some(l) = h.lines.last_mut() {
                    l.last = true;
                }
            }
            continue;
        }
        if line.starts_with(b"diff --git ") {
            old_path = None;
            path = None;
        } else if let Some(p) = line.strip_prefix(b"--- ") {
            old_path = side_path(p, b"a/");
        } else if let Some(p) = line.strip_prefix(b"+++ ") {
            path = side_path(p, b"b/").or_else(|| old_path.clone());
        } else if line.starts_with(b"@@") {
            let Some(head) = std::str::from_utf8(line).ok().and_then(crate::diff::head) else { continue };
            let Some(key) = path.clone().or_else(|| old_path.clone()) else { continue };
            path = Some(key.clone());
            let side = out.entry(key).or_default();
            if head.old_lines > 0 {
                side.del.0.push((head.old_start, head.old_lines));
            }
            if head.new_lines > 0 {
                side.add.0.push((head.new_start, head.new_lines));
            }
            side.hunks.push(Raw {
                old_start: head.old_start,
                old_lines: head.old_lines,
                new_start: head.new_start,
                new_lines: head.new_lines,
                lines: Vec::new(),
            });
            (ro, rn, o, n) = (head.old_lines, head.new_lines, head.old_start, head.new_start);
        }
    }
    out
}

/// The path on a `---`/`+++` line, without its prefix; None for /dev/null.
/// git quotes a path with odd characters in it ("a/sp\303\251").
fn side_path(raw: &[u8], prefix: &[u8]) -> Option<String> {
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    let raw = match raw.iter().position(|&b| b == b'\t') {
        Some(i) => &raw[..i],
        None => raw,
    };
    if raw == b"/dev/null" {
        return None;
    }
    let bytes = if raw.first() == Some(&b'"') { unquote(raw) } else { raw.to_vec() };
    let bytes = bytes.strip_prefix(prefix).map(<[u8]>::to_vec).unwrap_or(bytes);
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// git's C-style quoting taken off: \t \n \" \\ and octal \303.
pub fn unquote(raw: &[u8]) -> Vec<u8> {
    let inner = raw.strip_prefix(b"\"").and_then(|r| r.strip_suffix(b"\"")).unwrap_or(raw);
    let mut out = Vec::new();
    let mut i = 0;
    while i < inner.len() {
        let b = inner[i];
        if b != b'\\' || i + 1 >= inner.len() {
            out.push(b);
            i += 1;
            continue;
        }
        let c = inner[i + 1];
        match c {
            b'0'..=b'7' => {
                let mut v: u32 = 0;
                let mut k = 0;
                while k < 3 && i + 1 + k < inner.len() && (b'0'..=b'7').contains(&inner[i + 1 + k]) {
                    v = v * 8 + (inner[i + 1 + k] - b'0') as u32;
                    k += 1;
                }
                out.push(v as u8);
                i += 1 + k;
            }
            _ => {
                out.push(match c {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'r' => b'\r',
                    b'a' => 7,
                    b'b' => 8,
                    b'f' => 12,
                    b'v' => 11,
                    other => other,
                });
                i += 2;
            }
        }
    }
    out
}

/// Where old line N (one the diff keeps) is in the new version.
pub fn old_to_new(hunks: &[Raw], n: u32) -> u32 {
    let mut by: i64 = 0;
    for h in hunks {
        if n >= h.old_start + h.old_lines {
            by += h.new_lines as i64 - h.old_lines as i64;
        }
    }
    (n as i64 + by).max(1) as u32
}

/// Where new line N (one the diff keeps) was in the old version.
pub fn new_to_old(hunks: &[Raw], n: u32) -> u32 {
    let mut by: i64 = 0;
    for h in hunks {
        if n >= h.new_start + h.new_lines {
            by += h.new_lines as i64 - h.old_lines as i64;
        }
    }
    (n as i64 - by).max(1) as u32
}

// ---------------------------------------------------------------- what's reviewed

/// How the three are read: no colours, git's own diff of the lines as they
/// are (no external tool, no textconv filter), no context, and nearby
/// changes as hunks of their own: `diff.interHunkContext` would join them,
/// with the unchanged lines between them, which a hunk's span would count
/// as changed.
const DIFF: &[&str] =
    &["--no-color", "--no-ext-diff", "--no-textconv", "-U0", "--inter-hunk-context=0", "--src-prefix=a/", "--dst-prefix=b/"];

/// The `git diff` that reads one of the three: C (the last commit against the
/// files), A (the last commit against the index) or B (the index against
/// the files), for PATHS or the whole repository. A and B, which compare
/// the index, read a file added with `git add -N` as not in it yet
/// (`scan::ITA`).
pub fn diff_args(which: &str, base: &str, paths: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = vec!["diff".into()];
    match which {
        "C" => args.extend(["-M".to_string(), base.to_string()]),
        "A" => args.extend(["--cached".to_string(), crate::scan::ITA.into(), "-M".into(), base.to_string()]),
        _ => args.push(crate::scan::ITA.into()),
    }
    args.extend(DIFF.iter().map(|a| a.to_string()));
    if !paths.is_empty() {
        args.push("--".into());
        args.extend(paths.iter().map(|p| p.to_string()));
    }
    args
}

pub fn literal(p: &str) -> String {
    format!(":(literal){p}")
}

/// For every changed file: how many lines changed since the last commit, and
/// how many of those are reviewed (staged), from the three diffs' text. A
/// file nobody added yet has none reviewed; a binary one has no lines (None).
pub fn counts(files: &[File], c: &[u8], a: &[u8], b: &[u8]) -> HashMap<String, (u32, u32)> {
    let c = read(c);
    let a = read(a);
    let b = read(b);
    let none = Sides::default();
    let mut out = HashMap::new();
    for f in files {
        if f.binary {
            continue;
        }
        if f.untracked {
            out.insert(f.path.clone(), (f.add, 0));
            continue;
        }
        let cs = c.get(&f.path).unwrap_or(&none);
        let a_del = &a.get(&f.path).unwrap_or(&none).del;
        let b_add = &b.get(&f.path).unwrap_or(&none).add;
        let changed = cs.del.len() + cs.add.len();
        let reviewed = cs.del.overlap(a_del) + cs.add.len() - cs.add.overlap(b_add);
        out.insert(f.path.clone(), (changed, reviewed));
    }
    out
}

/// For one file's lines since the last commit: the removed ones the index
/// removes too, and the added ones the index doesn't have yet.
pub struct Flags {
    pub a_del: Ranges,
    pub b_add: Ranges,
    pub untracked: bool,
}

impl Flags {
    /// Whether a line of the diff since the last commit is reviewed.
    pub fn reviewed(&self, kind: char, old: Option<u32>, new: Option<u32>) -> Option<bool> {
        match kind {
            '-' => Some(!self.untracked && old.is_some_and(|n| self.a_del.has(n))),
            '+' => Some(!self.untracked && new.is_some_and(|n| !self.b_add.has(n))),
            _ => None,
        }
    }
}

/// The paths FILE's A diff (the last commit against the index) is read for:
/// both of a rename's names, so the index's rename reads as one change.
pub fn flag_paths(file: &File) -> Vec<String> {
    let mut paths = vec![literal(&file.path)];
    if let Some(old) = &file.old_path {
        paths.push(literal(old));
    }
    paths
}

/// FILE's flags from its A and B diffs' text (`flag_paths` for A, the file
/// alone for B). A file nobody added yet has no lines reviewed, and needs
/// no diff.
pub fn flags(file: &File, a: &[u8], b: &[u8]) -> Flags {
    if file.untracked {
        return Flags { a_del: Ranges::default(), b_add: Ranges::default(), untracked: true };
    }
    let a = read(a);
    let b = read(b);
    Flags {
        a_del: a.get(&file.path).map(|s| s.del.clone()).unwrap_or_default(),
        b_add: b.get(&file.path).map(|s| s.add.clone()).unwrap_or_default(),
        untracked: false,
    }
}

// ---------------------------------------------------------------- picking lines

/// A line picked in the panel: one the diff removes (its old number) or one
/// it adds (its new number).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Pick {
    Old(u32),
    New(u32),
}

/// "+10,+11,-4" or with runs, "+10:12,-4:6".
pub fn picks(spec: &str) -> Result<Vec<Pick>> {
    let bad = || {
        Error::new(Code::BadArgs, format!("--lines wants +N (an added line) and -N (a removed one), not {spec}"))
            .help("comma between them, A:B for a run: --lines +10:12,-4")
    };
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        // (Its first character may be any: "−4" is refused, not a panic.)
        let at = part.chars().next().map(char::len_utf8).unwrap_or(0);
        let (sign, rest) = part.split_at(at);
        let (a, b) = match rest.split_once(':') {
            Some((a, b)) => (a.parse::<u32>().map_err(|_| bad())?, b.parse::<u32>().map_err(|_| bad())?),
            None => {
                let n = rest.parse::<u32>().map_err(|_| bad())?;
                (n, n)
            }
        };
        if a == 0 || b < a || b - a > 1_000_000 {
            return Err(bad());
        }
        for n in a..=b {
            out.push(match sign {
                "+" => Pick::New(n),
                "-" => Pick::Old(n),
                _ => return Err(bad()),
            });
        }
    }
    if out.is_empty() {
        return Err(bad());
    }
    Ok(out)
}

/// Which lines of HUNKS the picks are: (hunk, line) places.
type Chosen = std::collections::HashSet<(usize, usize)>;

fn choose(hunks: &[Raw], want: impl Fn(&RawLine) -> bool) -> Chosen {
    let mut out = Chosen::new();
    for (hi, h) in hunks.iter().enumerate() {
        for (li, l) in h.lines.iter().enumerate() {
            if (l.kind == b'-' || l.kind == b'+') && want(l) {
                out.insert((hi, li));
            }
        }
    }
    out
}

fn every(hunks: &[Raw]) -> usize {
    hunks.iter().map(|h| h.lines.iter().filter(|l| l.kind == b'-' || l.kind == b'+').count()).sum()
}

// ---------------------------------------------------------------- text, rebuilt

/// A file's text as lines, and whether its last line ends with a newline.
pub fn lines_of(bytes: &[u8]) -> (Vec<Vec<u8>>, bool) {
    if bytes.is_empty() {
        return (Vec::new(), true);
    }
    let ends = bytes.ends_with(b"\n");
    let body = if ends { &bytes[..bytes.len() - 1] } else { bytes };
    (body.split(|&b| b == b'\n').map(<[u8]>::to_vec).collect(), ends)
}

fn join(lines: Vec<(Vec<u8>, bool)>) -> Vec<u8> {
    let mut out = Vec::new();
    let n = lines.len();
    for (i, (text, nl)) in lines.into_iter().enumerate() {
        out.extend_from_slice(&text);
        // A line in the middle always ends; the last one as its own does.
        if i + 1 < n || nl {
            out.push(b'\n');
        }
    }
    out
}

/// The order a hunk's LINES are walked in when only some of them are picked:
/// row by row as side by side shows them (`diff::side_by_side`: inside a
/// change the k-th removed line beside the k-th added one, a longer run's
/// last lines beside nothing after the pairs; git's no-newline note is a
/// mark on its line here, `last`, so it ends nothing). The two halves of a
/// pair are walked one after the other: the removed one first when
/// OLD_FIRST (forward, which keeps what the old side has unless it's
/// picked), else the added one first (revert, which keeps what the new side
/// has).
///
/// So a pair picked whole changes in its own place, a half picked alone
/// goes right after the half that stays, and a change picked whole (or not
/// at all) comes out exactly as the diff's own order puts it.
fn paired(lines: &[RawLine], old_first: bool) -> Vec<usize> {
    let mut out = Vec::with_capacity(lines.len());
    for row in crate::diff::side_by_side(lines, |l| l.kind as char) {
        match row {
            (Some(old), Some(new)) if old != new => out.extend(if old_first { [old, new] } else { [new, old] }),
            (Some(i), _) | (None, Some(i)) => out.push(i),
            (None, None) => {}
        }
    }
    out
}

/// The old side with the CHOSEN changes made: what staging those lines leaves
/// in the index (OLD the index's text, HUNKS the index against the file).
/// Inside a change a picked added line goes in at the removed line beside it
/// (`paired`): in its place when that one is picked too, right after it when
/// it stays.
pub fn forward(old: &[u8], hunks: &[Raw], chosen: &Chosen) -> Vec<u8> {
    let (base, ends) = lines_of(old);
    let total = base.len() as u32;
    let line = |n: u32| -> (Vec<u8>, bool) { (base[(n - 1) as usize].clone(), n < total || ends) };
    let mut out: Vec<(Vec<u8>, bool)> = Vec::new();
    let mut at = 1u32;
    for (hi, h) in hunks.iter().enumerate() {
        while at < h.old_start && at <= total {
            out.push(line(at));
            at += 1;
        }
        for li in paired(&h.lines, true) {
            let l = &h.lines[li];
            let picked = chosen.contains(&(hi, li));
            match l.kind {
                b' ' => {
                    out.push(line(at));
                    at += 1;
                }
                b'-' => {
                    if !picked {
                        out.push(line(at));
                    }
                    at += 1;
                }
                b'+' if picked => out.push((l.text.clone(), !l.last)),
                _ => {}
            }
        }
    }
    while at <= total {
        out.push(line(at));
        at += 1;
    }
    join(out)
}

/// The new side with the CHOSEN changes taken back out: what unstaging those
/// lines leaves in the index (NEW the index, HUNKS the last commit against
/// it), or what throwing them away leaves in the file (NEW the file, HUNKS the
/// index against it; `put_back` writes those lines as the file writes its
/// own). Inside a change a picked removed line comes back at the added line
/// beside it (`paired`): in its place when that one is picked too, right
/// after it when it stays.
pub fn revert(new: &[u8], hunks: &[Raw], chosen: &Chosen) -> Vec<u8> {
    let (base, ends) = lines_of(new);
    let total = base.len() as u32;
    let line = |n: u32| -> (Vec<u8>, bool) { (base[(n - 1) as usize].clone(), n < total || ends) };
    let out = walk(total, hunks, chosen)
        .into_iter()
        .filter_map(|step| match step {
            Step::Own { n, kept: true, .. } => Some(line(n)),
            Step::Own { .. } => None,
            Step::Put(hi, li) => {
                let l = &hunks[hi].lines[li];
                Some((l.text.clone(), !l.last))
            }
        })
        .collect();
    join(out)
}

/// What `revert` does at each line it passes, in order.
enum Step {
    /// Line N of the new side, kept or taken out (a picked added line); AT is
    /// its place in the hunks when they have it (one of their added or
    /// unchanged lines), whose text is git's.
    Own { n: u32, kept: bool, at: Option<(usize, usize)> },
    /// A removed line of the hunks put back: (hunk, line).
    Put(usize, usize),
}

/// `revert`'s walk of a new side of TOTAL lines.
fn walk(total: u32, hunks: &[Raw], chosen: &Chosen) -> Vec<Step> {
    let mut out = Vec::new();
    let mut at = 1u32;
    for (hi, h) in hunks.iter().enumerate() {
        while at < h.new_start && at <= total {
            out.push(Step::Own { n: at, kept: true, at: None });
            at += 1;
        }
        for li in paired(&h.lines, false) {
            let l = &h.lines[li];
            let picked = chosen.contains(&(hi, li));
            match l.kind {
                b' ' => {
                    out.push(Step::Own { n: at, kept: true, at: Some((hi, li)) });
                    at += 1;
                }
                b'+' => {
                    out.push(Step::Own { n: at, kept: !picked, at: Some((hi, li)) });
                    at += 1;
                }
                b'-' if picked => out.push(Step::Put(hi, li)),
                _ => {}
            }
        }
    }
    while at <= total {
        out.push(Step::Own { n: at, kept: true, at: None });
        at += 1;
    }
    out
}

/// What throwing the CHOSEN lines of FILE away leaves in it (HUNKS the index
/// against it): `revert`, with each line put back written with the line
/// ending the file uses where it goes.
///
/// git converts some files' line ends (core.autocrlf, a `text`/`eol`
/// attribute): their lines end in CR LF on the disk and in LF in git, and
/// git's diff and index have no CR, so a line put back from them would end
/// in LF among the file's CR LF (git shows no change, but warns). Such a line
/// gets a CR when the nearest line of the file that stays, before it (after
/// it, at the top), is git's own text of that line with a CR before its
/// newline: a CR git adds. (A line whose own text ends in a CR gets no second
/// one, as git's checkout adds a CR only where an LF has none.) Otherwise it
/// is written as the index has it, byte for byte: a file whose mix of endings
/// is in git keeps its mix, and a file git writes as it is keeps what it has.
/// The file's last line, with no newline, gets one when lines are put back
/// below it: that ending follows the same rule. INDEX is the index's text,
/// git's text of the lines the hunks don't have (None when FILE has no CR:
/// then nothing gets one).
pub fn put_back(file: &[u8], hunks: &[Raw], chosen: &Chosen, index: Option<&[u8]>) -> Vec<u8> {
    let (base, ends) = lines_of(file);
    let total = base.len() as u32;
    let steps = walk(total, hunks, chosen);
    let index_lines = index.map(|t| lines_of(t).0).unwrap_or_default();
    let has_nl = |n: u32| n < total || ends;
    // Whether line N of the file ends in a CR git adds.
    let git_cr = |n: u32, at: Option<(usize, usize)>| -> bool {
        let Some(mine) = base.get((n as usize).wrapping_sub(1)) else { return false };
        if !has_nl(n) || !mine.ends_with(b"\r") {
            return false;
        }
        let theirs = match at {
            Some((hi, li)) => Some(hunks[hi].lines[li].text.as_slice()),
            None => index_lines.get((new_to_old(hunks, n) as usize).wrapping_sub(1)).map(Vec::as_slice),
        };
        theirs.is_some_and(|t| mine[..mine.len() - 1] == *t)
    };
    // The lines of the file that stay and end with a newline, and whether
    // git adds their CR, in walk order.
    let own: Vec<(usize, bool)> = steps
        .iter()
        .enumerate()
        .filter_map(|(i, s)| match *s {
            Step::Own { n, kept: true, at } if has_nl(n) => Some((i, git_cr(n, at))),
            _ => None,
        })
        .collect();
    let near = |i: usize| own.iter().rev().find(|(j, _)| *j < i).or_else(|| own.iter().find(|(j, _)| *j > i)).is_some_and(|&(_, cr)| cr);
    let mut out: Vec<(Vec<u8>, bool, bool)> = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        match *step {
            Step::Own { n, kept: true, .. } => out.push((base[(n - 1) as usize].clone(), has_nl(n), !has_nl(n) && near(i))),
            Step::Own { .. } => {}
            Step::Put(hi, li) => {
                let l = &hunks[hi].lines[li];
                out.push((l.text.clone(), !l.last, near(i)));
            }
        }
    }
    // A line ends with a newline in the middle, and at the end when it had one.
    let rows = out.len();
    let out = out
        .into_iter()
        .enumerate()
        .map(|(i, (mut text, nl, cr))| {
            if cr && (i + 1 < rows || nl) && !text.ends_with(b"\r") {
                text.push(b'\r');
            }
            (text, nl)
        })
        .collect();
    join(out)
}

// ---------------------------------------------------------------- what the index and the files hold

/// A file's entry in the index: "mode oid", or None when the index hasn't it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    path: String,
    line: Option<String>,
    /// Added with `git add -N` (intent to add): there, but empty.
    ita: bool,
}

fn entries(repo: &Repo, paths: &[String]) -> Result<Vec<Entry>> {
    // Every path's two reads at once, then each read as it would be alone.
    let mut b = Batch::new();
    for p in paths {
        b.add(&repo.top, &["ls-files", "-s", "-z", "--", &literal(p)]);
        b.add(&repo.top, &["status", "--porcelain=v2", "-z", "-uno", "--", &literal(p)]);
    }
    let mut outs = b.run().into_iter();
    let mut out = Vec::new();
    for p in paths {
        let (ls, st) = (outs.next().expect("every read answers"), outs.next().expect("every read answers"));
        let ls = need(ls?, "git ls-files", &repo.top)?;
        let text = ls.text();
        let mut line = None;
        for rec in text.split('\0').filter(|r| !r.is_empty()) {
            let (head, name) = rec.split_once('\t').unwrap_or((rec, ""));
            if name != p {
                continue;
            }
            let mut parts = head.split(' ');
            let (mode, oid, stage) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or("0"));
            if stage != "0" {
                return Err(Error::new(Code::Conflict, format!("{p} is in a merge conflict"))
                    .help("settle it with git first (lazygit, ^b g); Rift leaves conflicts to git")
                    .at(repo.top.display().to_string()));
            }
            line = Some(format!("{mode} {oid}"));
        }
        let st = st?;
        let ita = st.text().split('\0').any(|r| r.starts_with("1 .A ") && r.ends_with(&format!(" {p}")));
        out.push(Entry { path: p.clone(), line, ita });
    }
    Ok(out)
}

/// What a file holds now: its bytes (or a link's target), its mode; None
/// when there's no file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Held {
    bytes: Vec<u8>,
    mode: u32,
    link: bool,
}

fn held(path: &Path) -> Result<Option<Held>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(crate::err::io(&format!("can't read {}", path.display()), e)),
    };
    if meta.file_type().is_symlink() {
        let to = std::fs::read_link(path).map_err(|e| crate::err::io(&format!("can't read {}", path.display()), e))?;
        return Ok(Some(Held { bytes: to.as_os_str().as_encoded_bytes().to_vec(), mode: 0, link: true }));
    }
    if meta.is_dir() {
        return Err(Error::new(Code::NoSuchFile, format!("{} is a folder", path.display())));
    }
    let bytes = std::fs::read(path).map_err(|e| crate::err::io(&format!("can't read {}", path.display()), e))?;
    Ok(Some(Held { bytes, mode: mode_of(&meta), link: false }))
}

#[cfg(unix)]
fn mode_of(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o7777
}
#[cfg(not(unix))]
fn mode_of(_meta: &std::fs::Metadata) -> u32 {
    0o644
}

/// Puts H back at PATH (None: no file there), through a file beside it and a
/// rename, so it is never half written.
fn put(path: &Path, h: Option<&Held>) -> Result<()> {
    let gone = || match std::fs::symlink_metadata(path) {
        Ok(_) => std::fs::remove_file(path).map_err(|e| crate::err::io(&format!("can't remove {}", path.display()), e)),
        Err(_) => Ok(()),
    };
    let Some(h) = h else { return gone() };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| crate::err::io(&format!("can't make {}", dir.display()), e))?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.rift-{}",
        path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    if h.link {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(&h.bytes), &tmp)
                .map_err(|e| crate::err::io(&format!("can't write {}", path.display()), e))?;
        }
    } else {
        std::fs::write(&tmp, &h.bytes).map_err(|e| crate::err::io(&format!("can't write {}", path.display()), e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(h.mode))
                .map_err(|e| crate::err::io(&format!("can't write {}", path.display()), e))?;
        }
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        crate::err::io(&format!("can't write {}", path.display()), e)
    })
}

fn index_text(repo: &Repo, path: &str) -> Result<Vec<u8>> {
    let out = git(&repo.top, &["cat-file", "blob", &format!(":{path}")])?;
    Ok(if out.ok() { out.out } else { Vec::new() })
}

fn head_mode(repo: &Repo, path: &str) -> Option<String> {
    if repo.initial {
        return None;
    }
    let out = git(&repo.top, &["ls-tree", "-z", &repo.base, "--", &literal(path)]).ok()?;
    let text = out.text();
    text.split('\0').find(|r| !r.is_empty()).and_then(|r| r.split(' ').next()).map(str::to_string)
}

fn binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8000).any(|&b| b == 0)
}

/// Writes BYTES as a blob and points the index's PATH at it.
fn set_index(repo: &Repo, path: &str, bytes: &[u8], mode: &str) -> Result<()> {
    let oid = need(git_input(&repo.top, &["hash-object", "-w", "--stdin", "--no-filters"], bytes)?, "git hash-object", &repo.top)?;
    let oid = oid.text().trim().to_string();
    need(
        git_write(&repo.top, &["update-index", "--add", "--cacheinfo", &format!("{mode},{oid},{path}")])?,
        "git update-index",
        &repo.top,
    )?;
    Ok(())
}

// ---------------------------------------------------------------- undo

/// What a change of Rift's replaced, and what it left, kept in Rift's own
/// folder in /tmp (which a restart is allowed to forget).
struct Undo {
    before: Vec<Entry>,
    after: Vec<Entry>,
    files_before: Vec<(String, Option<Held>)>,
    files_after: Vec<(String, Option<Held>)>,
}

fn keep(repo: &Repo, what: &str, u: &Undo) -> Result<PathBuf> {
    let dir = crate::patch::keep_dir()?;
    let stamp = crate::patch::unique();
    let mut blobs = 0usize;
    let mut save = |h: &Option<Held>| -> Result<Value> {
        let Some(h) = h else { return Ok(Value::Null) };
        blobs += 1;
        let file = dir.join(format!("undo-{stamp}-{blobs}.bin"));
        std::fs::write(&file, &h.bytes).map_err(|e| crate::err::io("can't write the undo", e))?;
        Ok(json!({ "file": file.display().to_string(), "mode": h.mode, "link": h.link }))
    };
    let ent = |e: &Entry| json!({ "path": e.path, "entry": e.line, "ita": e.ita });
    let mut files = Vec::new();
    for ((path, b), (_, a)) in u.files_before.iter().zip(u.files_after.iter()) {
        files.push(json!({ "path": path, "before": save(b)?, "after": save(a)? }));
    }
    let manifest = json!({
        "rift": 1,
        "what": what,
        "top": repo.top.display().to_string(),
        "index": u.before.iter().zip(u.after.iter()).map(|(b, a)| json!({ "before": ent(b), "after": ent(a) })).collect::<Vec<_>>(),
        "files": files,
    });
    let path = dir.join(format!("undo-{stamp}.json"));
    std::fs::write(&path, serde_json::to_string(&manifest).unwrap_or_default())
        .map_err(|e| crate::err::io("can't write the undo", e))?;
    Ok(path)
}

fn entry_of(v: &Value) -> Entry {
    Entry {
        path: v["path"].as_str().unwrap_or("").to_string(),
        line: v["entry"].as_str().map(str::to_string),
        ita: v["ita"].as_bool().unwrap_or(false),
    }
}

fn held_of(v: &Value) -> Result<Option<Held>> {
    if v.is_null() {
        return Ok(None);
    }
    let file = v["file"].as_str().unwrap_or("");
    let bytes = std::fs::read(file).map_err(|e| crate::err::io("can't read the undo", e))?;
    Ok(Some(Held { bytes, mode: v["mode"].as_u64().unwrap_or(0o644) as u32, link: v["link"].as_bool().unwrap_or(false) }))
}

/// Takes PATHS out of the index, whatever their entries hold (git rm
/// --cached would refuse an entry that differs from both the file and the
/// last commit). A path the index hasn't is no matter.
fn drop_index(repo: &Repo, paths: &[String]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut input = Vec::new();
    for p in paths {
        input.extend_from_slice(p.as_bytes());
        input.push(0);
    }
    need(git_input(&repo.top, &["update-index", "--force-remove", "-z", "--stdin"], &input)?, "git update-index", &repo.top)?;
    Ok(())
}

/// Puts the index entries back as ENTRIES had them.
fn restore_index(repo: &Repo, list: &[Entry]) -> Result<()> {
    let gone: Vec<String> = list.iter().filter(|e| e.line.is_none() || e.ita).map(|e| e.path.clone()).collect();
    drop_index(repo, &gone)?;
    let mut info = Vec::new();
    for e in list.iter().filter(|e| e.line.is_some() && !e.ita) {
        info.extend_from_slice(format!("{} 0\t{}", e.line.as_deref().unwrap_or(""), e.path).as_bytes());
        info.push(0);
    }
    if !info.is_empty() {
        need(git_input(&repo.top, &["update-index", "-z", "--index-info"], &info)?, "git update-index", &repo.top)?;
    }
    let ita: Vec<String> = list.iter().filter(|e| e.ita).map(|e| literal(&e.path)).collect();
    if !ita.is_empty() {
        let mut args = vec!["add".to_string(), "-N".into(), "--".into()];
        args.extend(ita);
        need(git_write(&repo.top, &args)?, "git add -N", &repo.top)?;
    }
    Ok(())
}

/// What an undo did: the files it touched, and the redo, a snapshot in the
/// same format of what it replaced, so `rift undo` with it does the thing
/// again (and answers with its own redo).
pub struct Undone {
    pub files: Vec<String>,
    pub redo: PathBuf,
}

/// `rift undo`: what a stage, an unstage or a throw-away replaced, put back,
/// unless the file or its index entry changed since (then nothing is
/// touched, and it says which).
pub fn undo(repo: &Repo, manifest: &Path) -> Result<Undone> {
    let text = std::fs::read_to_string(manifest)
        .map_err(|e| Error::new(Code::NoSuchFile, format!("can't read {}: {e}", manifest.display())))?;
    let m: Value = serde_json::from_str(&text).map_err(|_| Error::new(Code::BadArgs, format!("{} isn't one of Rift's undos", manifest.display())))?;
    if m["top"].as_str() != Some(&repo.top.display().to_string()) {
        return Err(Error::new(Code::BadArgs, "that undo is for another repository").at(repo.top.display().to_string()));
    }
    let index: Vec<(Entry, Entry)> = m["index"].as_array().cloned().unwrap_or_default().iter()
        .map(|x| (entry_of(&x["before"]), entry_of(&x["after"]))).collect();
    let mut files = Vec::new();
    for x in m["files"].as_array().cloned().unwrap_or_default() {
        files.push((x["path"].as_str().unwrap_or("").to_string(), held_of(&x["before"])?, held_of(&x["after"])?));
    }
    // Nothing is put back over something newer.
    let paths: Vec<String> = index.iter().map(|(b, _)| b.path.clone()).collect();
    let now = entries(repo, &paths)?;
    for ((_, after), now) in index.iter().zip(now.iter()) {
        if after != now {
            return Err(Error::new(Code::Changed, format!("{} was staged or unstaged since", after.path))
                .help("Rift won't undo over that: what's staged now stays")
                .at(repo.top.display().to_string()));
        }
    }
    for (path, _, after) in &files {
        if held(&repo.top.join(path))? != *after {
            return Err(Error::new(Code::Changed, format!("{path} changed since"))
                .help("Rift won't undo over that: the file stays as it is now")
                .at(repo.top.display().to_string()));
        }
    }
    for (path, before, _) in &files {
        put(&repo.top.join(path), before.as_ref())?;
    }
    restore_index(repo, &index.iter().map(|(b, _)| b.clone()).collect::<Vec<_>>())?;
    let mut touched: Vec<String> = paths;
    for (p, _, _) in files {
        if !touched.contains(&p) {
            touched.push(p);
        }
    }
    // Done: an undo is taken once, so the manifest goes. What it replaced
    // is the redo: the same snapshot with its two sides swapped, kept beside
    // it (the blobs are shared, so they stay).
    let swap = |x: &Value| json!({ "before": x["after"], "after": x["before"] });
    let redo = json!({
        "rift": 1,
        "what": m["what"],
        "top": m["top"],
        "index": m["index"].as_array().map(|list| list.iter().map(swap).collect::<Vec<_>>()).unwrap_or_default(),
        "files": m["files"].as_array().map(|list| list.iter().map(|x| {
            let mut v = swap(x);
            v["path"] = x["path"].clone();
            v
        }).collect::<Vec<_>>()).unwrap_or_default(),
    });
    let dir = crate::patch::keep_dir()?;
    let path = dir.join(format!("undo-{}.json", crate::patch::unique()));
    std::fs::write(&path, serde_json::to_string(&redo).unwrap_or_default())
        .map_err(|e| crate::err::io("can't write the redo", e))?;
    let _ = std::fs::remove_file(manifest);
    Ok(Undone { files: touched, redo: path })
}

// ---------------------------------------------------------------- stage, unstage, throw away

/// What a stage or a throw-away did: the files it changed (none when the
/// lines asked for were already that way), and the undo.
pub struct Done {
    pub files: Vec<String>,
    pub undo: Option<PathBuf>,
}

fn paths_of(file: &File) -> Vec<String> {
    let mut p = vec![file.path.clone()];
    if let Some(old) = &file.old_path {
        p.push(old.clone());
    }
    p
}

/// The lines left to review in FILE (the index against it, B), and what of
/// it is reviewed already (the last commit against the index, A, when
/// SOURCE numbers removed lines by the last commit): both diffs read at
/// once. A new file's lines are all of it, and none is reviewed.
fn left(repo: &Repo, file: &File, ita: bool, source: &Source) -> Result<(Vec<Raw>, Vec<Raw>)> {
    let want_a = !(matches!(source, Source::Todo) || file.untracked);
    let mut batch = Batch::new();
    let lit = literal(&file.path);
    let at_b = (!(file.untracked || ita)).then(|| batch.add(&repo.top, &diff_args("B", &repo.base, &[&lit])));
    let refs = flag_paths(file);
    let at_a = want_a.then(|| batch.add(&repo.top, &diff_args("A", &repo.base, &refs.iter().map(String::as_str).collect::<Vec<_>>())));
    let mut outs: Vec<Option<Result<crate::run::Out>>> = batch.run().into_iter().map(Some).collect();
    let b = match at_b {
        Some(i) => {
            let out = need(outs[i].take().expect("read once")?, "git diff", &repo.top)?;
            read(&out.out).remove(&file.path).map(|s| s.hunks).unwrap_or_default()
        }
        None => {
            let now = std::fs::read(repo.top.join(&file.path)).unwrap_or_default();
            let (lines, ends) = lines_of(&now);
            let n = lines.len() as u32;
            if n == 0 {
                Vec::new()
            } else {
                let lines = lines.into_iter().enumerate().map(|(i, text)| RawLine {
                    kind: b'+', old: None, new: Some(i as u32 + 1), text, last: i as u32 + 1 == n && !ends,
                }).collect();
                vec![Raw { old_start: 1, old_lines: 0, new_start: 1, new_lines: n, lines }]
            }
        }
    };
    let a = match at_a {
        Some(i) => {
            let out = need(outs[i].take().expect("read once")?, "git diff", &repo.top)?;
            read(&out.out).remove(&file.path).map(|s| s.hunks).unwrap_or_default()
        }
        None => Vec::new(),
    };
    Ok((b, a))
}

/// Which lines of B (the index against the file) PICKS are. SOURCE says how
/// a removed line is numbered: from the last commit (diff), or from the
/// index (todo); A says where the last commit's lines are in the index.
fn in_b(a: &[Raw], b: &[Raw], picks: &[Pick], source: &Source) -> Chosen {
    let a_del = Ranges(a.iter().filter(|h| h.old_lines > 0).map(|h| (h.old_start, h.old_lines)).collect());
    let mut olds = std::collections::HashSet::new();
    let mut news = std::collections::HashSet::new();
    for p in picks {
        match *p {
            Pick::New(n) => {
                news.insert(n);
            }
            Pick::Old(n) if matches!(source, Source::Todo) => {
                olds.insert(n);
            }
            // Removed in the index already: reviewed, nothing left to do.
            Pick::Old(n) if a_del.has(n) => {}
            Pick::Old(n) => {
                olds.insert(old_to_new(a, n));
            }
        }
    }
    choose(b, |l| match l.kind {
        b'+' => l.new.is_some_and(|n| news.contains(&n)),
        _ => l.old.is_some_and(|n| olds.contains(&n)),
    })
}

/// Stages (or with UNSTAGE takes back) FILES whole, or PICKS of one file's
/// lines. Reviewed is staged, so this is what `m` does.
pub fn stage(repo: &Repo, files: &[File], picks: Option<&[Pick]>, source: &Source, unstage: bool) -> Result<Done> {
    if matches!(source, Source::Show(_)) {
        return Err(Error::new(Code::BadArgs, "a commit is already made: there's nothing in it to stage")
            .help("staging is for what isn't committed yet: --source diff or todo"));
    }
    if unstage && matches!(source, Source::Todo) && picks.is_some() {
        return Err(Error::new(Code::BadArgs, "nothing staged shows in todo, so nothing there can be unstaged")
            .help("unstage lines from --source diff, where the staged ones show"));
    }
    if !unstage && matches!(source, Source::Staged) {
        return Err(Error::new(Code::BadArgs, "everything in staged is reviewed already: there's nothing to stage")
            .help("m there takes a review back: --unstage"));
    }
    let mut paths = Vec::new();
    for f in files {
        if f.conflict {
            return Err(Error::new(Code::Conflict, format!("{} is in a merge conflict", f.path))
                .help("settle it with git first (lazygit, ^b g); Rift leaves conflicts to git")
                .at(repo.top.display().to_string()));
        }
        for p in paths_of(f) {
            if !paths.contains(&p) {
                paths.push(p);
            }
        }
    }
    let before = entries(repo, &paths)?;
    let whole = |paths: &[String]| -> Result<()> {
        // A rename's old name, gone from the files and the index, isn't
        // something git add can name.
        let lits: Vec<String> = paths
            .iter()
            .filter(|p| unstage || repo.top.join(p).symlink_metadata().is_ok() || before.iter().any(|e| &e.path == *p && e.line.is_some()))
            .map(|p| literal(p))
            .collect();
        if lits.is_empty() {
            return Ok(());
        }
        if !unstage {
            let mut args = vec!["add".to_string(), "-A".into(), "--".into()];
            args.extend(lits);
            need(git_write(&repo.top, &args)?, "git add", &repo.top)?;
        } else if repo.initial {
            // No commit to go back to: unstaged is new to git again.
            drop_index(repo, paths)?;
        } else {
            let mut args = vec!["reset".to_string(), "-q".into(), repo.base.clone(), "--".into()];
            args.extend(lits);
            // git reset exits 1 when files are left changed: that's fine.
            let out = git_write(&repo.top, &args)?;
            if !out.ok() && !out.err.trim().is_empty() {
                need(out, "git reset", &repo.top)?;
            }
        }
        Ok(())
    };
    match picks {
        None => whole(&paths)?,
        Some(picks) => {
            let [file] = files else {
                return Err(Error::new(Code::BadArgs, "--lines is for one file at a time").help("one --path with it"));
            };
            let ita = before.first().is_some_and(|e| e.ita);
            if file.binary {
                return Err(Error::new(Code::BadArgs, format!("{} is binary: it has no lines to stage", file.path))
                    .help("stage it whole: no --lines"));
            }
            if !unstage {
                let (b, a) = left(repo, file, ita, source)?;
                let chosen = in_b(&a, &b, picks, source);
                if chosen.is_empty() {
                    return Ok(Done { files: Vec::new(), undo: None });
                }
                if chosen.len() == every(&b) {
                    whole(&paths)?;
                } else {
                    let old = if file.untracked || ita { Vec::new() } else { index_text(repo, &file.path)? };
                    if binary(&old) {
                        return Err(Error::new(Code::BadArgs, format!("{} is binary: it has no lines to stage", file.path)));
                    }
                    let mode = before[0].line.as_deref().and_then(|l| l.split(' ').next()).map(str::to_string)
                        .or_else(|| head_mode(repo, &file.path))
                        .unwrap_or_else(|| worktree_mode(&repo.top.join(&file.path)));
                    if mode == "120000" || mode == "160000" {
                        return Err(Error::new(Code::BadArgs, format!("{} is a link: it stages whole", file.path)));
                    }
                    set_index(repo, &file.path, &forward(&old, &b, &chosen), &mode)?;
                }
            } else {
                let ps = flag_paths(file);
                let refs: Vec<&str> = ps.iter().map(String::as_str).collect();
                // From staged, an added line is already the index's number: B
                // (the index against the file) has nothing to say.
                let staged = matches!(source, Source::Staged);
                let mut batch = Batch::new();
                batch.add(&repo.top, &diff_args("A", &repo.base, &refs));
                if !file.untracked && !staged {
                    batch.add(&repo.top, &diff_args("B", &repo.base, &refs[..1]));
                }
                let mut outs = batch.run().into_iter();
                let a_out = need(outs.next().expect("A answers")?, "git diff", &repo.top)?;
                let a = read(&a_out.out).remove(&file.path).map(|s| s.hunks).unwrap_or_default();
                let b = match outs.next() {
                    Some(out) => read(&need(out?, "git diff", &repo.top)?.out).remove(&file.path).map(|s| s.hunks).unwrap_or_default(),
                    None => Vec::new(),
                };
                let b_add = Ranges(b.iter().filter(|h| h.new_lines > 0).map(|h| (h.new_start, h.new_lines)).collect());
                let mut olds = std::collections::HashSet::new();
                let mut news = std::collections::HashSet::new();
                for p in picks {
                    match *p {
                        Pick::Old(n) => {
                            olds.insert(n);
                        }
                        Pick::New(n) if staged => {
                            news.insert(n);
                        }
                        // Not in the index yet: not reviewed, nothing to take back.
                        Pick::New(n) if b_add.has(n) => {}
                        Pick::New(n) => {
                            news.insert(new_to_old(&b, n));
                        }
                    }
                }
                let chosen = choose(&a, |l| match l.kind {
                    b'+' => l.new.is_some_and(|n| news.contains(&n)),
                    _ => l.old.is_some_and(|n| olds.contains(&n)),
                });
                if chosen.is_empty() {
                    return Ok(Done { files: Vec::new(), undo: None });
                }
                if chosen.len() == every(&a) {
                    whole(&paths)?;
                } else {
                    let now = index_text(repo, &file.path)?;
                    let mode = before[0].line.as_deref().and_then(|l| l.split(' ').next()).map(str::to_string)
                        .or_else(|| head_mode(repo, file.old_path.as_deref().unwrap_or(&file.path)))
                        .unwrap_or_else(|| "100644".to_string());
                    set_index(repo, &file.path, &revert(&now, &a, &chosen), &mode)?;
                }
            }
        }
    }
    let after = entries(repo, &paths)?;
    let changed: Vec<String> = before.iter().zip(after.iter()).filter(|(b, a)| b != a).map(|(b, _)| b.path.clone()).collect();
    if changed.is_empty() {
        return Ok(Done { files: Vec::new(), undo: None });
    }
    let u = Undo { before, after, files_before: Vec::new(), files_after: Vec::new() };
    let what = if unstage { "unstaged" } else { "staged" };
    Ok(Done { files: changed, undo: Some(keep(repo, what, &u)?) })
}

fn worktree_mode(path: &Path) -> String {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => "120000".into(),
        Ok(m) if mode_of(&m) & 0o111 != 0 => "100755".into(),
        _ => "100644".into(),
    }
}

/// Throws away what's left to review: FILES' changes since the index (a file
/// nobody added goes), or PICKS of one file's lines. What's staged stays:
/// reviewed lines are never thrown away.
pub fn discard(repo: &Repo, files: &[File], picks: Option<&[Pick]>, source: &Source) -> Result<Done> {
    if matches!(source, Source::Show(_)) {
        return Err(Error::new(Code::BadArgs, "a commit can't be thrown away here").help("that's for git (lazygit, ^b g)"));
    }
    if matches!(source, Source::Staged) {
        return Err(Error::new(Code::BadArgs, "a staged change is reviewed: Rift never throws it away").help("m takes the review back first"));
    }
    let mut paths = Vec::new();
    for f in files {
        if f.conflict {
            return Err(Error::new(Code::Conflict, format!("{} is in a merge conflict", f.path))
                .help("settle it with git first (lazygit, ^b g)")
                .at(repo.top.display().to_string()));
        }
        if !paths.contains(&f.path) {
            paths.push(f.path.clone());
        }
    }
    let before = entries(repo, &paths)?;
    let mut files_before = Vec::new();
    for p in &paths {
        files_before.push((p.clone(), held(&repo.top.join(p))?));
    }
    for (i, f) in files.iter().enumerate() {
        let ita = before.iter().find(|e| e.path == f.path).is_some_and(|e| e.ita);
        let full = repo.top.join(&f.path);
        let whole = |f: &File| -> Result<()> {
            if f.untracked || ita {
                put(&full, None)?;
                if ita {
                    drop_index(repo, std::slice::from_ref(&f.path))?;
                }
                Ok(())
            } else {
                need(git_write(&repo.top, &["checkout", "-q", "--", &literal(&f.path)])?, "git checkout", &repo.top).map(|_| ())
            }
        };
        match picks {
            None => whole(f)?,
            Some(picks) => {
                if files.len() != 1 {
                    return Err(Error::new(Code::BadArgs, "--lines is for one file at a time").help("one --path with it"));
                }
                let (b, a) = left(repo, f, ita, source)?;
                let chosen = in_b(&a, &b, picks, source);
                if chosen.is_empty() {
                    continue;
                }
                if chosen.len() == every(&b) {
                    whole(f)?;
                    continue;
                }
                let Some(now) = files_before[i].1.clone() else {
                    return Err(Error::new(Code::NoSuchFile, format!("{} isn't there any more", f.path)));
                };
                if now.link || binary(&now.bytes) {
                    return Err(Error::new(Code::BadArgs, format!("{} has no lines to throw away one by one", f.path))
                        .help("throw it away whole: no --lines"));
                }
                // The index's text, for the endings of the lines put back
                // (`put_back`), only when there is a CR to follow.
                let puts = chosen.iter().any(|&(hi, li)| b[hi].lines[li].kind == b'-');
                let index = if puts && now.bytes.contains(&b'\r') { Some(index_text(repo, &f.path)?) } else { None };
                put(&full, Some(&Held { bytes: put_back(&now.bytes, &b, &chosen, index.as_deref()), ..now }))?;
            }
        }
    }
    let after = entries(repo, &paths)?;
    let mut files_after = Vec::new();
    for p in &paths {
        files_after.push((p.clone(), held(&repo.top.join(p))?));
    }
    let changed: Vec<String> = paths.iter().enumerate()
        .filter(|(i, _)| files_before[*i].1 != files_after[*i].1 || before[*i] != after[*i])
        .map(|(_, p)| p.clone()).collect();
    if changed.is_empty() {
        return Ok(Done { files: Vec::new(), undo: None });
    }
    let u = Undo { before, after, files_before, files_after };
    Ok(Done { files: changed, undo: Some(keep(repo, "threw away", &u)?) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hunks(diff: &str) -> Vec<Raw> {
        read(diff.as_bytes()).into_values().next().map(|s| s.hunks).unwrap_or_default()
    }
    fn all(h: &[Raw]) -> Chosen {
        choose(h, |_| true)
    }

    const ONE: &str = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -2 +2,2 @@\n-b\n+B\n+B2\n@@ -4,0 +6 @@\n+after d\n";

    #[test]
    fn reads_the_lines_each_hunk_removes_and_adds() {
        let got = read(ONE.as_bytes());
        let f = &got["f"];
        assert_eq!(f.del, Ranges(vec![(2, 1)]));
        assert_eq!(f.add, Ranges(vec![(2, 2), (6, 1)]));
        assert_eq!(f.hunks.len(), 2);
        assert_eq!(f.hunks[1].old_start, 5, "an insertion after line 4 goes before line 5");
        assert_eq!(f.hunks[0].lines[0], RawLine { kind: b'-', old: Some(2), new: None, text: b"b".to_vec(), last: false });
    }

    #[test]
    fn nearby_changes_stay_hunks_of_their_own_whatever_the_config_says() {
        // 20 lines, 5 and 8 changed, and diff.interHunkContext set in the
        // repository: git would write one hunk with 6 and 7 in it, and the
        // hunk's span would count them as changed.
        let dir = std::env::temp_dir().join(format!("rift-hunks-{}", crate::patch::unique()));
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| assert!(git_write(&dir, args).unwrap().ok(), "{args:?}");
        let lines = |changed: &[u32]| (1..=20).map(|i| if changed.contains(&i) { format!("x{i}\n") } else { format!("{i}\n") }).collect::<String>();
        run(&["init", "-q"]);
        run(&["config", "diff.interHunkContext", "5"]);
        std::fs::write(dir.join("f.txt"), lines(&[])).unwrap();
        run(&["add", "f.txt"]);
        std::fs::write(dir.join("f.txt"), lines(&[5, 8])).unwrap();
        let args = diff_args("B", "HEAD", &[]);
        assert!(args.contains(&"-U0".to_string()) && args.contains(&"--inter-hunk-context=0".to_string()), "{args:?}");
        let out = git(&dir, &args).unwrap();
        let f = &read(&out.out)["f.txt"];
        assert_eq!((&f.del, &f.add, f.hunks.len()), (&Ranges(vec![(5, 1), (8, 1)]), &Ranges(vec![(5, 1), (8, 1)]), 2));
        for which in ["C", "A"] {
            assert!(diff_args(which, "HEAD", &[]).contains(&"--inter-hunk-context=0".to_string()), "{which}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_removed_line_that_reads_like_a_header_is_a_line() {
        let d = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,2 +1 @@\n--- x\n-+++ y\n+z\ndiff --git a/g b/g\n--- a/g\n+++ b/g\n@@ -1 +1 @@\n-1\n+2\n";
        let got = read(d.as_bytes());
        assert_eq!(got["f"].hunks[0].lines.len(), 3);
        assert_eq!(got["f"].hunks[0].lines[0].text, b"-- x".to_vec());
        assert_eq!(got["g"].del, Ranges(vec![(1, 1)]));
    }

    #[test]
    fn a_deleted_file_goes_by_its_old_path_and_odd_names_are_unquoted() {
        let d = "diff --git a/gone b/gone\ndeleted file mode 100644\n--- a/gone\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-a\n-b\n\
diff --git \"a/sp\\303\\251ce\" \"b/sp\\303\\251ce\"\n--- \"a/sp\\303\\251ce\"\n+++ \"b/sp\\303\\251ce\"\n@@ -1 +1 @@\n-x\n+y\n";
        let got = read(d.as_bytes());
        assert_eq!(got["gone"].del, Ranges(vec![(1, 2)]));
        assert!(got.contains_key("sp\u{e9}ce"), "{:?}", got.keys());
    }

    #[test]
    fn no_newline_at_the_end_is_kept_on_its_line() {
        let d = "--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+a\n";
        let h = hunks(d);
        assert!(h[0].lines[0].last && !h[0].lines[1].last);
    }

    #[test]
    fn crlf_and_bytes_that_arent_utf8_stay_as_they_are() {
        let d = b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\r\n+\xe9\r\n";
        let h = read(d).remove("f").unwrap().hunks;
        assert_eq!(h[0].lines[1].text, b"\xe9\r".to_vec());
    }

    #[test]
    fn lines_overlap_and_move_between_versions() {
        let a = Ranges(vec![(2, 3), (10, 1)]);
        assert!(a.has(4) && !a.has(5) && a.has(10));
        assert_eq!(a.len(), 4);
        assert_eq!(a.overlap(&Ranges(vec![(3, 10)])), 3);
        let h = hunks(ONE);
        assert_eq!(old_to_new(&h, 1), 1);
        assert_eq!(old_to_new(&h, 3), 4, "after a line became two");
        assert_eq!(old_to_new(&h, 5), 7, "after the insertion too");
        assert_eq!(new_to_old(&h, 4), 3);
        assert_eq!(new_to_old(&h, 7), 5);
    }

    #[test]
    fn picks_read_signs_and_runs() {
        assert_eq!(picks("+2,-3:4").unwrap(), vec![Pick::New(2), Pick::Old(3), Pick::Old(4)]);
        for bad in ["", "2", "+0", "+5:3", "*1", "+x", "+1:"] {
            assert!(picks(bad).is_err(), "{bad}");
        }
        // A sign that isn't ASCII (a typographic minus or dash, an accent) is
        // refused like any other, not a panic.
        for bad in ["\u{2212}1", "\u{2013}1", "\u{e9}1", "+1,\u{2212}2"] {
            assert_eq!(picks(bad).unwrap_err().code, Code::BadArgs, "{bad}");
        }
    }

    #[test]
    fn staging_some_lines_makes_only_those_changes() {
        let old = b"a\nb\nc\nd\n";
        let h = hunks(ONE);
        // Only the first hunk's added B (not its removal, not B2).
        let chosen = choose(&h, |l| l.kind == b'+' && l.new == Some(2));
        assert_eq!(forward(old, &h, &chosen), b"a\nb\nB\nc\nd\n".to_vec());
        // The removal and B2.
        let chosen = choose(&h, |l| l.kind == b'-' || l.new == Some(3));
        assert_eq!(forward(old, &h, &chosen), b"a\nB2\nc\nd\n".to_vec());
        // Everything is the new file.
        assert_eq!(forward(old, &h, &all(&h)), b"a\nB\nB2\nc\nd\nafter d\n".to_vec());
        assert_eq!(forward(old, &h, &Chosen::new()), old.to_vec(), "nothing chosen, nothing changes");
    }

    #[test]
    fn taking_lines_back_out_leaves_the_rest() {
        let new = b"a\nB\nB2\nc\nd\nafter d\n";
        let h = hunks(ONE);
        let chosen = choose(&h, |l| l.kind == b'+' && l.new == Some(6));
        assert_eq!(revert(new, &h, &chosen), b"a\nB\nB2\nc\nd\n".to_vec());
        let chosen = choose(&h, |l| l.kind == b'-');
        // b comes back right after B, the line beside it (side by side pairs
        // b with B), not above the change.
        assert_eq!(revert(new, &h, &chosen), b"a\nB\nb\nB2\nc\nd\nafter d\n".to_vec());
        assert_eq!(revert(new, &h, &all(&h)), b"a\nb\nc\nd\n".to_vec());
    }

    #[test]
    fn the_last_line_keeps_or_loses_its_newline_as_the_side_it_came_from() {
        // a, b (no newline) -> a, b, c (newline): adding c after b gives b its newline.
        let d = "--- a/f\n+++ b/f\n@@ -2 +2,2 @@\n-b\n\\ No newline at end of file\n+b\n+c\n";
        let h = hunks(d);
        let only_c = choose(&h, |l| l.kind == b'+' && l.new == Some(3));
        assert_eq!(forward(b"a\nb", &h, &only_c), b"a\nb\nc\n".to_vec());
        let only_fix = choose(&h, |l| l.old == Some(2) || l.new == Some(2));
        assert_eq!(forward(b"a\nb", &h, &only_fix), b"a\nb\n".to_vec());
        assert_eq!(forward(b"a\nb", &h, &Chosen::new()), b"a\nb".to_vec());
        assert_eq!(revert(b"a\nb\nc\n", &h, &only_c), b"a\nb\n".to_vec());
    }

    #[test]
    fn a_whole_new_file_from_nothing() {
        let d = "--- /dev/null\n+++ b/n\n@@ -0,0 +1,3 @@\n+x\n+y\n+z\n";
        let h = hunks(d);
        let two = choose(&h, |l| l.new != Some(2));
        assert_eq!(forward(b"", &h, &two), b"x\nz\n".to_vec());
        assert_eq!(revert(b"x\ny\nz\n", &h, &two), b"y\n".to_vec());
    }

    // ------------------------------------------------ picks inside a change

    /// One file's hunks from their @@ lines and lines alone.
    fn hunk_of(body: &str) -> Vec<Raw> {
        hunks(&format!("--- a/f\n+++ b/f\n{body}"))
    }

    /// The lines "-N" (removed, by its old number) and "+N" (added, by its
    /// new number) name in H, as --lines writes them.
    fn at(h: &[Raw], spec: &str) -> Chosen {
        let want = picks(spec).unwrap();
        choose(h, |l| {
            want.iter().any(|p| match *p {
                Pick::Old(n) => l.kind == b'-' && l.old == Some(n),
                Pick::New(n) => l.kind == b'+' && l.new == Some(n),
            })
        })
    }

    /// A file's text from a list like "1-39 400 41 420 43-45": each word is
    /// a line, and A-B is the lines A to B, each one's text its number.
    fn file_of(list: &str) -> Vec<u8> {
        let mut out = String::new();
        for w in list.split_whitespace() {
            match w.split_once('-').map(|(a, b)| (a.parse::<u32>(), b.parse::<u32>())) {
                Some((Ok(a), Ok(b))) => (a..=b).for_each(|i| out.push_str(&format!("{i}\n"))),
                _ => out.push_str(&format!("{w}\n")),
            }
        }
        out.into_bytes()
    }

    /// The order `paired` walks lines of these kinds in, both ways round.
    fn order(kinds: &str) -> (Vec<usize>, Vec<usize>) {
        let lines: Vec<RawLine> =
            kinds.bytes().map(|kind| RawLine { kind, old: None, new: None, text: Vec::new(), last: false }).collect();
        (paired(&lines, true), paired(&lines, false))
    }

    // Lines 39 to 43 of a file, each line's text its number, with 40-42
    // changed to 400, 410 and 420: git shows one change, -40 -41 -42 +400
    // +410 +420, and side by side shows 40|400, 41|410, 42|420.
    const BUG: &str = "@@ -40,3 +40,3 @@\n-40\n-41\n-42\n+400\n+410\n+420\n";
    // Three removed lines and two added ones: 10|100, 11|110, and 12 beside nothing.
    const THREE_TWO: &str = "@@ -10,3 +10,2 @@\n-10\n-11\n-12\n+100\n+110\n";
    // Two removed and three added: 10|100, 11|110, and 120 beside nothing.
    const TWO_THREE: &str = "@@ -10,2 +10,3 @@\n-10\n-11\n+100\n+110\n+120\n";
    // Two changes in one hunk, as git writes them with diff.interHunkContext
    // set: 3-4 became 30-40, 7-8 became 70-80, and 5-6 between them stayed.
    const TWO_IN_ONE: &str = "@@ -3,6 +3,6 @@\n-3\n-4\n+30\n+40\n 5\n 6\n-7\n-8\n+70\n+80\n";

    #[test]
    fn a_change_pairs_its_lines_as_side_by_side_does() {
        // The k-th removed line beside the k-th added one; forward walks a
        // pair removed half first, revert added half first.
        assert_eq!(order("---+++"), (vec![0, 3, 1, 4, 2, 5], vec![3, 0, 4, 1, 5, 2]));
        // A longer run's lines past the last pair come after the pairs.
        assert_eq!(order("---++"), (vec![0, 3, 1, 4, 2], vec![3, 0, 4, 1, 2]));
        assert_eq!(order("--+++"), (vec![0, 2, 1, 3, 4], vec![2, 0, 3, 1, 4]));
        // Nothing beside them: only removed, only added.
        assert_eq!(order("--"), (vec![0, 1], vec![0, 1]));
        assert_eq!(order("++"), (vec![0, 1], vec![0, 1]));
        // An unchanged line ends a change: 0 and 3 aren't a pair.
        assert_eq!(order("- +"), (vec![0, 1, 2], vec![0, 1, 2]));
        assert_eq!(order("-+ -++ "), (vec![0, 1, 2, 3, 4, 5, 6], vec![1, 0, 2, 4, 3, 5, 6]));
        // So does a removed line after added ones.
        assert_eq!(order("-+-+"), (vec![0, 1, 2, 3], vec![1, 0, 3, 2]));
        assert_eq!(order("+-"), (vec![0, 1], vec![0, 1]));
        assert_eq!(order(""), (vec![], vec![]));
    }

    #[test]
    fn a_pair_picked_whole_changes_in_its_own_place() {
        let old = file_of("1-45");
        let new = file_of("1-39 400 410 420 43-45");
        let h = hunk_of(BUG);
        // rift discard --lines -41,+41: line 41 back as it was, the others still changed.
        assert_eq!(revert(&new, &h, &at(&h, "-41,+41")), file_of("1-39 400 41 420 43-45"));
        // rift stage --lines -41,+41: the index gets 410 in 41's place.
        assert_eq!(forward(&old, &h, &at(&h, "-41,+41")), file_of("1-40 410 42-45"));
        // The first pair and the last one.
        assert_eq!(revert(&new, &h, &at(&h, "-40,+40")), file_of("1-39 40 410 420 43-45"));
        assert_eq!(revert(&new, &h, &at(&h, "-42,+42")), file_of("1-39 400 410 42 43-45"));
        assert_eq!(forward(&old, &h, &at(&h, "-40,+40")), file_of("1-39 400 41-45"));
        assert_eq!(forward(&old, &h, &at(&h, "-42,+42")), file_of("1-41 420 43-45"));
        // Two pairs of three.
        assert_eq!(revert(&new, &h, &at(&h, "-40,+40,-42,+42")), file_of("1-39 40 410 42 43-45"));
        assert_eq!(forward(&old, &h, &at(&h, "-40,+40,-42,+42")), file_of("1-39 400 41 420 43-45"));
        // The whole change, and none of it, are what they always were.
        assert_eq!(forward(&old, &h, &all(&h)), new);
        assert_eq!(revert(&new, &h, &all(&h)), old);
        assert_eq!(forward(&old, &h, &Chosen::new()), old);
        assert_eq!(revert(&new, &h, &Chosen::new()), new);
    }

    #[test]
    fn a_half_picked_alone_goes_right_after_the_half_that_stays() {
        let old = file_of("1-45");
        let new = file_of("1-39 400 410 420 43-45");
        let h = hunk_of(BUG);
        // Staging 410 alone: it goes in after 41, which stays.
        assert_eq!(forward(&old, &h, &at(&h, "+41")), file_of("1-41 410 42-45"));
        // Staging 41's removal alone: 41 goes, nothing comes in.
        assert_eq!(forward(&old, &h, &at(&h, "-41")), file_of("1-40 42-45"));
        // Bringing 41 back alone: it comes back after 410, which stays.
        assert_eq!(revert(&new, &h, &at(&h, "-41")), file_of("1-39 400 410 41 420 43-45"));
        // Throwing 410 away alone: it goes, and 41 stays removed.
        assert_eq!(revert(&new, &h, &at(&h, "+41")), file_of("1-39 400 420 43-45"));
        // A half of each of two pairs.
        assert_eq!(forward(&old, &h, &at(&h, "+40,+42")), file_of("1-40 400 41 42 420 43-45"));
        assert_eq!(revert(&new, &h, &at(&h, "-40,-42")), file_of("1-39 400 40 410 420 42 43-45"));
    }

    #[test]
    fn a_line_beside_nothing_keeps_its_place_after_the_pairs() {
        // Three removed, two added: 12 has nothing beside it.
        let old = file_of("1-20");
        let new = file_of("1-9 100 110 13-20");
        let h = hunk_of(THREE_TWO);
        // Brought back alone, 12 comes back below the added lines, where it was.
        assert_eq!(revert(&new, &h, &at(&h, "-12")), file_of("1-9 100 110 12 13-20"));
        assert_eq!(revert(&new, &h, &at(&h, "-10")), file_of("1-9 100 10 110 13-20"));
        assert_eq!(revert(&new, &h, &at(&h, "-11,+11,-12")), file_of("1-9 100 11 12 13-20"));
        assert_eq!(forward(&old, &h, &at(&h, "-12")), file_of("1-11 13-20"));
        assert_eq!(forward(&old, &h, &at(&h, "+11")), file_of("1-11 110 12-20"));
        assert_eq!(forward(&old, &h, &at(&h, "+10,+11,-12")), file_of("1-9 10 100 11 110 13-20"));
        // Two removed, three added: 120 has nothing beside it.
        let new = file_of("1-9 100 110 120 12-20");
        let h = hunk_of(TWO_THREE);
        // Staged alone, 120 goes in after the change's removed lines.
        assert_eq!(forward(&old, &h, &at(&h, "+12")), file_of("1-11 120 12-20"));
        assert_eq!(forward(&old, &h, &at(&h, "+10,+12")), file_of("1-9 10 100 11 120 12-20"));
        assert_eq!(forward(&old, &h, &at(&h, "-11,+11,+12")), file_of("1-10 110 120 12-20"));
        assert_eq!(revert(&new, &h, &at(&h, "+12")), file_of("1-9 100 110 12-20"));
        assert_eq!(revert(&new, &h, &at(&h, "-11")), file_of("1-9 100 110 11 120 12-20"));
        assert_eq!(revert(&new, &h, &at(&h, "-10,-11")), file_of("1-9 100 10 110 11 120 12-20"));
        assert_eq!(forward(&old, &h, &all(&h)), new);
        assert_eq!(revert(&new, &h, &all(&h)), old);
        // Several lines beside nothing keep their own order after the pair.
        let h = hunk_of("@@ -10,4 +10 @@\n-10\n-11\n-12\n-13\n+100\n");
        let new = file_of("1-9 100 14-20");
        assert_eq!(revert(&new, &h, &at(&h, "-12,-13")), file_of("1-9 100 12 13 14-20"));
        assert_eq!(revert(&new, &h, &at(&h, "-10,-11,-13")), file_of("1-9 100 10 11 13 14-20"));
        assert_eq!(forward(&old, &h, &at(&h, "-11,-13")), file_of("1-10 12 14-20"));
        let h = hunk_of("@@ -10 +10,3 @@\n-10\n+100\n+110\n+120\n");
        let new = file_of("1-9 100 110 120 11-20");
        assert_eq!(forward(&old, &h, &at(&h, "+11,+12")), file_of("1-10 110 120 11-20"));
        assert_eq!(forward(&old, &h, &at(&h, "-10,+10,+12")), file_of("1-9 100 120 11-20"));
        assert_eq!(revert(&new, &h, &at(&h, "-10")), file_of("1-9 100 10 110 120 11-20"));
    }

    #[test]
    fn two_changes_in_one_hunk_and_picks_that_span_an_unchanged_line() {
        let old = file_of("1-10");
        let new = file_of("1 2 30 40 5 6 70 80 9 10");
        let h = hunk_of(TWO_IN_ONE);
        // Picks in both changes.
        assert_eq!(forward(&old, &h, &at(&h, "-4,+4,+7")), file_of("1 2 3 40 5 6 7 70 8 9 10"));
        assert_eq!(revert(&new, &h, &at(&h, "-3,-7,+7")), file_of("1 2 30 3 40 5 6 7 80 9 10"));
        // A run of picks across the unchanged lines between them: only the
        // changed lines in it are picked, and each change pairs on its own.
        assert_eq!(forward(&old, &h, &at(&h, "-4:7,+4:7")), file_of("1 2 3 40 5 6 70 8 9 10"));
        assert_eq!(revert(&new, &h, &at(&h, "-4:7,+4:7")), file_of("1 2 30 4 5 6 7 80 9 10"));
        // An unchanged line itself, chosen, stays: there's nothing to pick in it.
        let mut odd = Chosen::new();
        odd.insert((0, 4));
        assert_eq!((forward(&old, &h, &odd), revert(&new, &h, &odd)), (old.clone(), new.clone()));
        // A removed line, an unchanged one, then an added one: two changes,
        // not a pair. 2 went, X came after 3.
        let h = hunk_of("@@ -2,2 +2,2 @@\n-2\n 3\n+X\n");
        let (old, new) = (file_of("1-5"), file_of("1 3 X 4 5"));
        assert_eq!(forward(&old, &h, &at(&h, "+3")), file_of("1 2 3 X 4 5"));
        assert_eq!(forward(&old, &h, &at(&h, "-2")), file_of("1 3 4 5"));
        assert_eq!(revert(&new, &h, &at(&h, "-2")), file_of("1 2 3 X 4 5"));
        assert_eq!(revert(&new, &h, &at(&h, "+3")), file_of("1 3 4 5"));
        // A change that only removes, unchanged lines, a change, an unchanged
        // line, a change (3 went, 6-7 became 60, 9 became 90): each run ends
        // at the unchanged line after it.
        let h = hunk_of("@@ -3,7 +3,5 @@\n-3\n 4\n 5\n-6\n-7\n+60\n 8\n-9\n+90\n");
        let (old, new) = (file_of("1-12"), file_of("1 2 4 5 60 8 90 10-12"));
        assert_eq!(forward(&old, &h, &at(&h, "+5")), file_of("1-6 60 7-12"));
        assert_eq!(revert(&new, &h, &at(&h, "-7")), file_of("1 2 4 5 60 7 8 90 10-12"));
        assert_eq!(revert(&new, &h, &at(&h, "-3,-6")), file_of("1-5 60 6 8 90 10-12"));
        // Two hunks, a pick in each, as git writes them with no context.
        let h = hunk_of("@@ -3,2 +3,2 @@\n-3\n-4\n+30\n+40\n@@ -7,2 +7,2 @@\n-7\n-8\n+70\n+80\n");
        let (old, new) = (file_of("1-10"), file_of("1 2 30 40 5 6 70 80 9 10"));
        assert_eq!(forward(&old, &h, &at(&h, "+3,-8,+8")), file_of("1 2 3 30 4 5 6 7 80 9 10"));
        assert_eq!(revert(&new, &h, &at(&h, "-3,-8,+8")), file_of("1 2 30 3 40 5 6 70 8 9 10"));
    }

    #[test]
    fn a_last_line_with_no_newline_keeps_its_place_and_its_ending() {
        // 2 and 3 (the last line, no newline) became 20, 30 and 40 (with
        // one): git's note sits on 3, and 3 is still beside 30.
        let h = hunk_of("@@ -2,2 +2,3 @@\n-2\n-3\n\\ No newline at end of file\n+20\n+30\n+40\n");
        assert!(h[0].lines[1].last, "{:?}", h[0].lines);
        let (old, new) = (b"1\n2\n3".to_vec(), b"1\n20\n30\n40\n".to_vec());
        // 3 back alone comes after 30; in the middle now, it ends with a newline.
        assert_eq!(revert(&new, &h, &at(&h, "-3")), b"1\n20\n30\n3\n40\n".to_vec());
        assert_eq!(revert(&new, &h, &at(&h, "-3,+3")), b"1\n20\n3\n40\n".to_vec());
        // Last again, it has none, as before.
        assert_eq!(revert(&new, &h, &at(&h, "-3,+3,+4")), b"1\n20\n3".to_vec());
        // 20 staged alone goes in after 2; 3 stays last, with no newline.
        assert_eq!(forward(&old, &h, &at(&h, "+2")), b"1\n2\n20\n3".to_vec());
        assert_eq!(forward(&old, &h, &at(&h, "+3")), b"1\n2\n3\n30\n".to_vec());
        assert_eq!(forward(&old, &h, &at(&h, "-3,+3")), b"1\n2\n30\n".to_vec());
        assert_eq!((forward(&old, &h, &all(&h)), revert(&new, &h, &all(&h))), (new.clone(), old.clone()));
        // The other way round: 30, the new last line, has no newline.
        let h = hunk_of("@@ -2,2 +2,2 @@\n-2\n-3\n+20\n+30\n\\ No newline at end of file\n");
        let (old, new) = (b"1\n2\n3\n".to_vec(), b"1\n20\n30".to_vec());
        assert_eq!(revert(&new, &h, &at(&h, "-2")), b"1\n20\n2\n30".to_vec());
        assert_eq!(revert(&new, &h, &at(&h, "-3")), b"1\n20\n30\n3\n".to_vec());
        assert_eq!(forward(&old, &h, &at(&h, "+2")), b"1\n2\n20\n3\n".to_vec());
        assert_eq!(forward(&old, &h, &at(&h, "+3")), b"1\n2\n3\n30".to_vec());
        assert_eq!((forward(&old, &h, &all(&h)), revert(&new, &h, &all(&h))), (new, old));
    }

    #[test]
    fn crlf_lines_pair_and_keep_their_endings() {
        let h = read(b"--- a/f\n+++ b/f\n@@ -2,2 +2,2 @@\n-b\r\n-c\r\n+B\r\n+C\r\n").remove("f").unwrap().hunks;
        let (old, new) = (b"a\r\nb\r\nc\r\nd\r\n".to_vec(), b"a\r\nB\r\nC\r\nd\r\n".to_vec());
        assert_eq!(revert(&new, &h, &at(&h, "-3")), b"a\r\nB\r\nC\r\nc\r\nd\r\n".to_vec());
        assert_eq!(revert(&new, &h, &at(&h, "-3,+3")), b"a\r\nB\r\nc\r\nd\r\n".to_vec());
        assert_eq!(forward(&old, &h, &at(&h, "+2")), b"a\r\nb\r\nB\r\nc\r\nd\r\n".to_vec());
        assert_eq!(forward(&old, &h, &at(&h, "-2,+2")), b"a\r\nB\r\nc\r\nd\r\n".to_vec());
    }

    // git converts this file's line ends (core.autocrlf, an eol attribute):
    // a b c d in the index (and in git's diff), CR LF on the disk, 2 and 4
    // changed there.
    const CONVERTED: &str = "@@ -2 +2 @@\n-b\n+B\n@@ -4 +4 @@\n-d\n+D\n";

    #[test]
    fn a_line_put_back_ends_as_the_file_ends_its_lines_when_git_converts_them() {
        let h = hunk_of(CONVERTED);
        let (index, file) = (b"a\nb\nc\nd\n".to_vec(), b"a\r\nB\r\nc\r\nD\r\n".to_vec());
        let back = |spec: &str| put_back(&file, &h, &at(&h, spec), Some(&index));
        // A pair, a half alone (after the line that stays), the other change.
        assert_eq!(back("-2,+2"), b"a\r\nb\r\nc\r\nD\r\n".to_vec());
        assert_eq!(back("-2"), b"a\r\nB\r\nb\r\nc\r\nD\r\n".to_vec());
        assert_eq!(back("-4,+4"), b"a\r\nB\r\nc\r\nd\r\n".to_vec());
        assert_eq!(back("-2,-4"), b"a\r\nB\r\nb\r\nc\r\nD\r\nd\r\n".to_vec());
        // Only added lines thrown away: nothing is put back.
        assert_eq!(back("+2"), b"a\r\nc\r\nD\r\n".to_vec());
        // As git's own text has it, the line would end in LF among CR LF.
        assert_eq!(revert(&file, &h, &at(&h, "-2,+2")), b"a\r\nb\nc\r\nD\r\n".to_vec());
        // An eol=crlf file whose added line the person wrote with LF alone:
        // the unchanged line above still says git adds the CR.
        let lf = b"a\r\nB\nc\r\nD\r\n".to_vec();
        assert_eq!(put_back(&lf, &h, &at(&h, "-2,+2"), Some(&index)), b"a\r\nb\r\nc\r\nD\r\n".to_vec());
        // The line above decides, not the one below: a CR LF line above and
        // the person's LF line below, or the other way round.
        let h1 = hunk_of("@@ -2 +2 @@\n-b\n+B\n");
        assert_eq!(put_back(b"a\r\nB\nc\n", &h1, &at(&h1, "-2,+2"), Some(b"a\nb\nc\n")), b"a\r\nb\r\nc\n".to_vec());
        assert_eq!(put_back(b"a\nB\nc\r\n", &h1, &at(&h1, "-2,+2"), Some(b"a\nb\nc\n")), b"a\nb\nc\r\n".to_vec());
        // A line whose own text in git ends in CR gets no second one, as git's
        // checkout adds a CR only where an LF has none.
        let h2 = hunk_of("@@ -2 +2 @@\n-b\r\n+B\n");
        assert_eq!(put_back(b"a\r\nB\r\nc\r\n", &h2, &at(&h2, "-2,+2"), Some(b"a\nb\r\nc\n")), b"a\r\nb\r\nc\r\n".to_vec());
        // git writes the file with LF: a line put back has LF too.
        let plain = b"a\nB\nc\nD\n".to_vec();
        assert_eq!(put_back(&plain, &h, &at(&h, "-2,+2"), None), b"a\nb\nc\nD\n".to_vec());
    }

    #[test]
    fn a_line_put_back_follows_the_unchanged_line_before_it_or_after_it_at_the_top() {
        // b deleted (a pure deletion: no line of the change stays): the
        // unchanged a above it says git adds the CR, by the index's a.
        let index = b"a\nb\nc\n".to_vec();
        let h = hunk_of("@@ -2 +1,0 @@\n-b\n");
        let file = b"a\r\nc\r\n".to_vec();
        assert_eq!(put_back(&file, &h, &at(&h, "-2"), Some(&index)), b"a\r\nb\r\nc\r\n".to_vec());
        // (Without the index's text nothing says the CR is git's.)
        assert_eq!(put_back(&file, &h, &at(&h, "-2"), None), b"a\r\nb\nc\r\n".to_vec());
        // The first line deleted: the line after it says.
        let h = hunk_of("@@ -1 +0,0 @@\n-a\n");
        assert_eq!(put_back(b"b\r\nc\r\n", &h, &at(&h, "-1"), Some(&index)), b"a\r\nb\r\nc\r\n".to_vec());
        // Several in a row, and a file that ends with no newline: its last
        // line gets one, CR LF too, when lines are put back below it.
        let h = hunk_of("@@ -2,3 +2 @@\n-b\n-c\n-d\n+B\n\\ No newline at end of file\n");
        let index = b"a\nb\nc\nd\n".to_vec();
        assert_eq!(put_back(b"a\r\nB", &h, &at(&h, "-3,-4"), Some(&index)), b"a\r\nB\r\nc\r\nd\r\n".to_vec());
        assert_eq!(put_back(b"a\r\nB", &h, &at(&h, "-2,+2,-3,-4"), Some(&index)), b"a\r\nb\r\nc\r\nd\r\n".to_vec());
        // The index's own last line had no newline: it still has none, last.
        let h = hunk_of("@@ -2 +2 @@\n-b\n\\ No newline at end of file\n+B\n");
        assert_eq!(put_back(b"a\r\nB\r\n", &h, &at(&h, "-2,+2"), Some(b"a\nb")), b"a\r\nb".to_vec());
    }

    #[test]
    fn a_files_own_mix_of_endings_stays_as_git_has_it() {
        // No conversion: git's text is the file's, CRs and all, so whatever
        // the lines around it end with, a line put back is the index's own.
        let index = b"a\r\nb\nc\r\nd\n".to_vec();
        // b (LF on purpose, between two CR LF lines) changed, and d.
        let h = hunk_of("@@ -2 +2 @@\n-b\n+B\r\n@@ -4 +4 @@\n-d\n+D\n");
        let file = b"a\r\nB\r\nc\r\nD\n".to_vec();
        for (spec, want) in [
            ("-2,+2", b"a\r\nb\nc\r\nD\n".to_vec()),
            ("-2", b"a\r\nB\r\nb\nc\r\nD\n".to_vec()),
            ("-4,+4", b"a\r\nB\r\nc\r\nd\n".to_vec()),
        ] {
            assert_eq!(put_back(&file, &h, &at(&h, spec), Some(&index)), want, "{spec}");
            assert_eq!(revert(&file, &h, &at(&h, spec)), want, "{spec}: what revert gives");
        }
        // b deleted: the CR LF line above it is git's own, so b keeps its LF.
        let h = hunk_of("@@ -2 +1,0 @@\n-b\n");
        assert_eq!(put_back(b"a\r\nc\r\nd\n", &h, &at(&h, "-2"), Some(&index)), index);
        // A CR LF file git doesn't convert: its lines come back with their CR.
        let h = hunk_of("@@ -2 +2 @@\n-b\r\n+B\r\n");
        assert_eq!(put_back(b"a\r\nB\r\n", &h, &at(&h, "-2,+2"), Some(b"a\r\nb\r\n")), b"a\r\nb\r\n".to_vec());
    }

    #[test]
    fn a_file_with_no_cr_gets_its_lines_back_as_revert_gives_them() {
        for (diff, file) in [(BUG, file_of("1-39 400 410 420 43-45")), (THREE_TWO, file_of("1-9 100 110 13-20")), (TWO_IN_ONE, file_of("1 2 30 40 5 6 70 80 9"))] {
            let h = hunk_of(diff);
            let lines: Vec<String> = h[0].lines.iter().filter(|l| l.kind != b' ').map(|l| match l.kind {
                b'-' => format!("-{}", l.old.unwrap()),
                _ => format!("+{}", l.new.unwrap()),
            }).collect();
            for k in 1..=lines.len() {
                for spec in lines.windows(k).map(|w| w.join(",")) {
                    assert_eq!(put_back(&file, &h, &at(&h, &spec), None), revert(&file, &h, &at(&h, &spec)), "{diff:?} {spec}");
                }
            }
        }
    }

    #[test]
    fn line_picks_pair_the_lines_the_word_marks_pair() {
        // The same diff read both ways (for the panel's words, and for picks):
        // the same lines are a pair, git's note between the runs or after them.
        for diff in [
            "@@ -2,2 +2,3 @@\n-2\n-3\n\\ No newline at end of file\n+20\n+30\n+40\n",
            "@@ -2,2 +2,2 @@\n-2\n-3\n+20\n+30\n\\ No newline at end of file\n",
            "@@ -3 +3 @@\n-c\n\\ No newline at end of file\n+C\n\\ No newline at end of file\n",
            "@@ -1,4 +1,2 @@\n-a\n-b\n-c\n+A\n x\n",
            "@@ -1,2 +1,4 @@\n-a\n+A\n+B\n+C\n x\n",
        ] {
            let shown = &crate::diff::parse(diff)[0];
            let words: Vec<(u32, u32)> = crate::diff::pairs(shown)
                .into_iter()
                .map(|(a, b)| (shown.lines[a].old.unwrap(), shown.lines[b].new.unwrap()))
                .collect();
            let h = hunk_of(diff);
            let walk = paired(&h[0].lines, true);
            let mut picks = Vec::new();
            for w in walk.windows(2) {
                let (a, b) = (&h[0].lines[w[0]], &h[0].lines[w[1]]);
                if a.kind == b'-' && b.kind == b'+' {
                    picks.push((a.old.unwrap(), b.new.unwrap()));
                }
            }
            assert!(!words.is_empty(), "{diff}");
            assert_eq!(words, picks, "{diff}");
        }
    }
}
