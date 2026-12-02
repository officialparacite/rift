//! rift: reads what changed in a folder and writes it as JSON.
//!
//! The panel in Herdr draws; this does the reading, the parsing and later the
//! applying, so both sides stay simple and the hard parts can be tested
//! without a window. Run it in a terminal and it explains itself; run it from
//! a program and it answers in JSON.
//!
//!     rift scan --root DIR [--root DIR...] [--source worktree|commit --rev REV]
//!     rift diff --root DIR --path FILE [--source ...] [--context N] [--no-syntax]
//!     rift check --message FILE
//!     rift patch --root DIR (--message FILE | --patch FILE)
//!     rift apply --root DIR --patch FILE [--only PATH] [--reverse] [--check]
//!     rift propose --root DIR --patch FILE --from NAME [--note TEXT]
//!     rift version
mod diff;
mod err;
mod patch;
mod proto;
mod run;
mod scan;
mod syntax;

use err::{Code, Error, Result};
use scan::{File, Repo, Source};
use serde_json::{json, Value};
use std::io::IsTerminal;

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Lines of one file's diff at most, so a 40 000-line change can't fill the
/// window's memory. The panel says when it happened.
const MAX_LINES: usize = 4000;
/// Characters of one line at most; the rest is cut and marked.
const MAX_COLS: usize = 2000;
/// Files bigger than this aren't coloured (the colouring reads them whole).
const MAX_COLOR: usize = 2 << 20;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flags = Flags::parse(&args);
    // JSON unless a person is looking: a terminal gets the readable form.
    let as_json = match &flags {
        Ok(f) => f.json || !std::io::stdout().is_terminal(),
        Err(_) => !std::io::stdout().is_terminal(),
    };
    let out = flags.and_then(work);
    match out {
        Ok(value) => {
            println!("{}", serde_json::to_string(&value).unwrap_or_else(|_| "{}".into()));
        }
        Err(e) => {
            if as_json {
                println!("{}", serde_json::to_string(&e.json()).unwrap_or_else(|_| "{}".into()));
            } else {
                eprintln!("{:?}", miette::Report::new(e));
            }
            std::process::exit(1);
        }
    }
}

// ---------------------------------------------------------------- arguments

struct Flags {
    cmd: String,
    roots: Vec<String>,
    path: Option<String>,
    source: Source,
    context: u32,
    syntax: bool,
    words: bool,
    json: bool,
    /// A rift message, a patch, who a change is from, its note, and the files
    /// of a patch to take (the rest are left out).
    message: Option<String>,
    patch: Option<String>,
    from: Option<String>,
    note: Option<String>,
    only: Vec<String>,
    reverse: bool,
    check: bool,
}

impl Flags {
    fn parse(args: &[String]) -> Result<Flags> {
        let mut f = Flags {
            cmd: String::new(),
            roots: Vec::new(),
            path: None,
            source: Source::Worktree,
            context: 3,
            syntax: true,
            words: true,
            json: false,
            message: None,
            patch: None,
            from: None,
            note: None,
            only: Vec::new(),
            reverse: false,
            check: false,
        };
        let mut rev: Option<String> = None;
        let mut kind = String::from("worktree");
        let mut i = 0usize;
        while i < args.len() {
            let a = args[i].as_str();
            let mut value = |name: &str| -> Result<String> {
                i += 1;
                args.get(i)
                    .cloned()
                    .ok_or_else(|| Error::new(Code::BadArgs, format!("{name} needs a value")))
            };
            match a {
                "--root" => f.roots.push(value("--root")?),
                "--path" => f.path = Some(value("--path")?),
                "--rev" => rev = Some(value("--rev")?),
                "--source" => kind = value("--source")?,
                "--context" => {
                    let v = value("--context")?;
                    f.context = v
                        .parse()
                        .map_err(|_| Error::new(Code::BadArgs, format!("--context wants a number, not {v}")))?;
                }
                "--message" => f.message = Some(value("--message")?),
                "--patch" => f.patch = Some(value("--patch")?),
                "--from" => f.from = Some(value("--from")?),
                "--note" => f.note = Some(value("--note")?),
                "--only" => f.only.push(value("--only")?),
                "--reverse" => f.reverse = true,
                "--check" => f.check = true,
                "--no-syntax" => f.syntax = false,
                "--no-words" => f.words = false,
                "--json" => f.json = true,
                "-h" | "--help" => {
                    f.cmd = "help".into();
                    return Ok(f);
                }
                "-V" | "--version" => {
                    f.cmd = "version".into();
                    return Ok(f);
                }
                _ if a.starts_with('-') => {
                    return Err(Error::new(Code::BadArgs, format!("no such option: {a}"))
                        .help("rift --help lists them"))
                }
                _ if f.cmd.is_empty() => f.cmd = a.to_string(),
                _ => return Err(Error::new(Code::BadArgs, format!("rift {}: nothing to do with {a}", f.cmd))),
            }
            i += 1;
        }
        f.source = match kind.as_str() {
            "worktree" => Source::Worktree,
            "commit" => Source::Commit(rev.unwrap_or_else(|| "HEAD".into())),
            other => {
                return Err(Error::new(Code::BadArgs, format!("no such source: {other}"))
                    .help("worktree (everything since the last commit) or commit"))
            }
        };
        if f.cmd.is_empty() {
            f.cmd = "help".into();
        }
        Ok(f)
    }

    fn root(&self) -> Result<String> {
        self.roots
            .first()
            .cloned()
            .ok_or_else(|| Error::new(Code::BadArgs, "--root says which folder to read"))
    }
}

const HELP: &str = "\
rift reads what changed in a folder and writes it as JSON.

  rift scan --root DIR [--root DIR...]     what changed, per folder
  rift diff --root DIR --path FILE         one file's diff, coloured
  rift check --message FILE                is this a rift message?
  rift patch --root DIR --message FILE     what that message would change
  rift apply --root DIR --patch FILE       make the change (--reverse undoes it)
  rift propose --root DIR --patch FILE --from NAME     a diff as a rift message
  rift version

Options
  --source worktree   everything since the last commit (the default)
  --source commit --rev REV   one commit's own change
  --context N         lines of context around each change (3)
  --no-syntax         skip the colours
  --no-words          skip the marks on the words that changed
  --json              JSON even in a terminal
  --only PATH         (apply) only this file of the patch, or PATH@2 for just
                      that file's second change; repeat it
  --check             (apply) would it land? change nothing
  --reverse           (apply) undo it
  --note TEXT         (propose) what the change is for
";

fn work(f: Flags) -> Result<Value> {
    match f.cmd.as_str() {
        "scan" => do_scan(&f),
        "diff" => do_diff(&f),
        "check" => do_check(&f),
        "patch" => do_patch(&f),
        "apply" => do_apply(&f),
        "propose" | "wrap" => do_propose(&f),
        "version" => Ok(json!({ "rift": 1, "kind": "version", "version": VERSION })),
        "help" => {
            print!("{HELP}");
            Ok(json!({ "rift": 1, "kind": "help", "version": VERSION }))
        }
        other => Err(Error::new(Code::BadArgs, format!("no such command: {other}"))
            .help("scan, diff, check, patch, apply, propose or version; rift --help explains them")),
    }
}

// ---------------------------------------------------------------- scan

fn do_scan(f: &Flags) -> Result<Value> {
    if f.roots.is_empty() {
        return Err(Error::new(Code::BadArgs, "--root says which folder to read")
            .help("one --root per space; they are read in order"));
    }
    let mut roots = Vec::new();
    for given in &f.roots {
        roots.push(scan_one(given, &f.source));
    }
    Ok(json!({ "rift": 1, "kind": "scan", "roots": roots }))
}

/// One folder's answer. A folder that can't be read doesn't stop the others:
/// its own error travels with it, so the panel can show it on that row.
fn scan_one(given: &str, source: &Source) -> Value {
    match scan_try(given, source) {
        Ok(v) => v,
        Err(e) => json!({
            "root": given,
            "ok": false,
            "repo": Value::Null,
            "source": source_json(source),
            "files": [],
            "add": 0,
            "del": 0,
            "error": e.json(),
        }),
    }
}

fn scan_try(given: &str, source: &Source) -> Result<Value> {
    let dir = run::folder(given)?;
    let Some(repo) = scan::repo_at(&dir)? else {
        return Ok(json!({
            "root": dir.display().to_string(),
            "ok": true,
            "repo": Value::Null,
            "source": source_json(source),
            "files": [],
            "add": 0,
            "del": 0,
            "error": Value::Null,
        }));
    };
    let (files, commit) = match source {
        Source::Worktree => (scan::worktree_files(&repo)?, None),
        Source::Commit(rev) => {
            let c = scan::commit_of(&repo, rev)?;
            (scan::commit_files(&repo, rev)?, Some(c))
        }
    };
    let add: u32 = files.iter().map(|f| f.add).sum();
    let del: u32 = files.iter().map(|f| f.del).sum();
    Ok(json!({
        "root": dir.display().to_string(),
        "ok": true,
        "repo": repo_json(&repo),
        "source": source_json(source),
        "commit": commit.map(|c| json!({
            "id": c.id, "short": c.short, "subject": c.subject, "author": c.author, "when": c.when,
        })),
        "files": files.iter().map(file_json).collect::<Vec<_>>(),
        "add": add,
        "del": del,
        "error": Value::Null,
    }))
}

fn repo_json(r: &Repo) -> Value {
    json!({
        "name": r.name,
        "top": r.top.display().to_string(),
        "branch": r.branch,
        "detached": r.branch.is_none(),
        "initial": r.initial,
        "upstream": r.upstream,
        "ahead": r.ahead,
        "behind": r.behind,
        "head": r.head,
    })
}

fn file_json(f: &File) -> Value {
    json!({
        "path": f.path,
        "old_path": f.old_path,
        "status": f.status.to_string(),
        "add": f.add,
        "del": f.del,
        "binary": f.binary,
        "untracked": f.untracked,
        "conflict": f.conflict,
    })
}

fn source_json(s: &Source) -> Value {
    json!({ "kind": s.name(), "rev": s.rev() })
}

// ---------------------------------------------------------------- diff

fn do_diff(f: &Flags) -> Result<Value> {
    let path = f
        .path
        .clone()
        .ok_or_else(|| Error::new(Code::BadArgs, "--path says which file's diff to read"))?;
    let dir = run::folder(&f.root()?)?;
    let repo = scan::repo_at(&dir)?.ok_or_else(|| {
        Error::new(Code::NotARepo, format!("{} isn't in a git repository", dir.display()))
            .help("in a folder that isn't a repository, changes come in through Rift itself")
    })?;
    let files = match &f.source {
        Source::Worktree => scan::worktree_files(&repo)?,
        Source::Commit(rev) => {
            // Asked about a commit that isn't there, say that, rather than
            // passing git's own usage line on.
            scan::commit_of(&repo, rev)?;
            scan::commit_files(&repo, rev)?
        }
    };
    let file = files
        .iter()
        .find(|x| x.path == path)
        .ok_or_else(|| {
            Error::new(Code::NoSuchFile, format!("nothing changed in {path}"))
                .help("rift scan lists the files that did")
                .at(repo.top.display().to_string())
        })?
        .clone();
    let text = scan::file_diff(&repo, &f.source, &file, f.context)?;
    let hunks = diff::parse(&text);
    // The colours come from the file as a whole, not from the diff: a quote
    // or a comment that opened higher up decides what the lines below are.
    let (old_text, new_text) = if f.syntax {
        scan::versions(&repo, &f.source, &file)
    } else {
        (None, None)
    };
    let old_spans = old_text
        .as_deref()
        .and_then(|t| syntax::highlight(file.old_path.as_deref().unwrap_or(&file.path), t, MAX_COLOR));
    let new_spans = new_text.as_deref().and_then(|t| syntax::highlight(&file.path, t, MAX_COLOR));
    let language = syntax::language(&file.path);

    let mut out_hunks = Vec::new();
    let mut budget = MAX_LINES;
    let mut truncated = false;
    for h in &hunks {
        if budget == 0 {
            truncated = true;
            break;
        }
        let before = budget;
        let lines = lines_json(h, f, old_spans.as_ref(), new_spans.as_ref(), &mut budget);
        if lines.len() < h.lines.len() || (before == budget && !h.lines.is_empty()) {
            truncated = true;
        }
        out_hunks.push(json!({
            "header": h.header,
            "section": h.section,
            "old_start": h.old_start,
            "old_lines": h.old_lines,
            "new_start": h.new_start,
            "new_lines": h.new_lines,
            "lines": lines,
        }));
    }
    Ok(json!({
        "rift": 1,
        "kind": "diff",
        "root": dir.display().to_string(),
        "repo": repo_json(&repo),
        "source": source_json(&f.source),
        "file": file_json(&file),
        "language": language,
        "binary": file.binary || (out_hunks.is_empty() && file.add == 0 && file.del == 0 && file.status != 'M'),
        "truncated": truncated,
        // The diff itself, so the panel can send this file's change on
        // without asking again.
        "patch": text,
        "hunks": out_hunks,
        "error": Value::Null,
    }))
}

/// One hunk's lines: which words changed inside each changed pair, the
/// colours each line's pieces carry, and the line cut into those pieces.
/// `budget` is how many lines may still be sent, so one enormous diff can't
/// fill the window's memory.
fn lines_json(
    h: &diff::Hunk,
    f: &Flags,
    old_spans: Option<&Vec<Vec<syntax::Span>>>,
    new_spans: Option<&Vec<Vec<syntax::Span>>>,
    budget: &mut usize,
) -> Vec<Value> {
    // Which words changed, for the pairs of lines that replace each other.
    let mut words: Vec<Vec<(usize, usize)>> = vec![Vec::new(); h.lines.len()];
    if f.words {
        for (a, b) in diff::pairs(h) {
            if let Some((left, right)) = diff::changed_words(&h.lines[a].text, &h.lines[b].text) {
                words[a] = left;
                words[b] = right;
            }
        }
    }
    let mut lines = Vec::new();
    for (i, line) in h.lines.iter().enumerate() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let (text, cut) = clip(&line.text);
        let spans: &[syntax::Span] = if cut {
            &[]
        } else {
            match line.kind {
                '-' => pick_in(old_spans, line.old),
                _ => pick_in(new_spans, line.new),
            }
        };
        let parts = diff::parts(&text, spans, &words[i]);
        lines.push(json!({
            "kind": line.kind.to_string(),
            "old": line.old,
            "new": line.new,
            "text": text,
            "cut": cut,
            "parts": parts.iter().map(|p| json!({
                "text": p.text,
                "class": p.class,
                "word": p.word,
            })).collect::<Vec<_>>(),
        }));
    }
    lines
}

/// A line's colours, by its number in that version of the file.
fn pick_in<'a>(spans: Option<&'a Vec<Vec<syntax::Span>>>, number: Option<u32>) -> &'a [syntax::Span] {
    let Some(all) = spans else { return &[] };
    let Some(n) = number else { return &[] };
    let i = (n as usize).saturating_sub(1);
    all.get(i).map(|v| v.as_slice()).unwrap_or(&[])
}

/// A very long line is cut, and says so, rather than being sent whole.
fn clip(text: &str) -> (String, bool) {
    if text.chars().count() <= MAX_COLS {
        return (text.to_string(), false);
    }
    let mut out: String = text.chars().take(MAX_COLS).collect();
    out.push('\u{2026}');
    (out, true)
}

// ---------------------------------------------------------------- messages and changes

/// Reads a rift message from a file, with the file's name in any complaint.
fn message_of(f: &Flags) -> Result<(String, proto::Message)> {
    let path = f
        .message
        .clone()
        .ok_or_else(|| Error::new(Code::BadArgs, "--message names the file holding the message"))?;
    let text = std::fs::read_to_string(&path)
        .map_err(|e| Error::new(Code::NoSuchFile, format!("can't read {path}: {e}")))?;
    let name = path.rsplit('/').next().unwrap_or(&path).to_string();
    let m = proto::read(&name, &text)?;
    Ok((text, m))
}

/// Is this a rift message, and what does it say? Nothing is read or written
/// in the repository: this is the judge of the format, for a panel or an
/// agent to ask before it trusts one.
fn do_check(f: &Flags) -> Result<Value> {
    let (_, m) = message_of(f)?;
    Ok(match m {
        proto::Message::Code { places } => json!({
            "rift": 1, "kind": "check", "message": "code",
            "places": places.iter().map(|p| json!({
                "file": p.file, "lines": [p.first, p.last], "code": p.code,
                "replace_with": p.replace_with, "note": p.note,
                "answered": p.replace_with.is_some() || p.note.is_some(),
            })).collect::<Vec<_>>(),
        }),
        proto::Message::Change { from, root, note, base, diff } => json!({
            "rift": 1, "kind": "check", "message": "change",
            "from": from, "root": root, "note": note, "base": base,
            "files": patch::files_in(&diff), "lines": diff.lines().count(),
        }),
    })
}

/// What a message or a patch would change, as a diff taken apart the same way
/// `rift diff` takes one apart, so the panel can show it before anybody says
/// yes. Nothing is changed here.
fn do_patch(f: &Flags) -> Result<Value> {
    let dir = run::folder(&f.root()?)?;
    // What the message says about itself: who it is from, what it is for, and
    // any remark on the lines it names. The panel shows these above the diff,
    // and keeps none of them.
    let mut from = Value::Null;
    let mut note = Value::Null;
    let mut base = Value::Null;
    let mut notes: Vec<Value> = Vec::new();
    let text = if let Some(path) = &f.patch {
        std::fs::read_to_string(path).map_err(|e| Error::new(Code::NoSuchFile, format!("can't read {path}: {e}")))?
    } else {
        let (_, m) = message_of(f)?;
        match &m {
            proto::Message::Change { from: who, note: why, base: against, .. } => {
                from = who.clone().map(Value::from).unwrap_or(Value::Null);
                note = why.clone().map(Value::from).unwrap_or(Value::Null);
                base = against.clone().map(Value::from).unwrap_or(Value::Null);
            }
            proto::Message::Code { places } => {
                for p in places.iter().filter(|p| p.note.is_some()) {
                    notes.push(json!({ "file": p.file, "lines": [p.first, p.last], "note": p.note }));
                }
            }
        }
        patch::of(&dir, &m)?
    };
    if text.trim().is_empty() {
        return Err(Error::new(Code::BadMessage, "that patch is empty").help("a unified diff, as git writes one"));
    }
    let repo = scan::repo_at(&dir)?;
    let files = patch::files_in(&text);
    // Would it land? git says, before anything is changed.
    let (lands, why) = match &repo {
        Some(r) => match patch::apply(r, &text, false, true) {
            Ok(_) => (true, Value::Null),
            Err(e) => (false, e.json()),
        },
        None => (false, Error::new(Code::NotARepo, format!("{} isn't in a git repository", dir.display()))
            .help("Rift makes changes through git, so the folder has to be in a repository").json()),
    };
    Ok(json!({
        "rift": 1,
        "kind": "patch",
        "root": dir.display().to_string(),
        "from": from,
        "note": note,
        "base": base,
        "notes": notes,
        "files": files.iter().map(|path| file_patch(&text, path, f)).collect::<Vec<_>>(),
        "patch": text,
        "lands": lands,
        "why": why,
        "error": Value::Null,
    }))
}

/// One file's part of a patch, with its lines taken apart (and coloured
/// against the file as it is now, which is what the change is against).
fn file_patch(text: &str, path: &str, f: &Flags) -> Value {
    let mine = patch::only(text, &patch::picks(text, &[path.to_string()]).unwrap_or_default());
    let hunks = diff::parse(&mine);
    let add: usize = hunks.iter().map(|h| h.lines.iter().filter(|l| l.kind == '+').count()).sum();
    let del: usize = hunks.iter().map(|h| h.lines.iter().filter(|l| l.kind == '-').count()).sum();
    json!({
        "path": path,
        "add": add,
        "del": del,
        "hunks": hunks.iter().map(|h| json!({
            "header": h.header,
            "section": h.section,
            "old_start": h.old_start,
            "old_lines": h.old_lines,
            "new_start": h.new_start,
            "new_lines": h.new_lines,
            "lines": lines_json(h, f, None, None, &mut usize::MAX.clone()),
        })).collect::<Vec<_>>(),
    })
}

/// Makes the change, all of it or none (that is `git apply`), and keeps the
/// patch so it can be undone. `--only` leaves the other files (or the other
/// single changes) out, `--check`
/// changes nothing and `--reverse` puts a change back.
fn do_apply(f: &Flags) -> Result<Value> {
    let dir = run::folder(&f.root()?)?;
    let repo = scan::repo_at(&dir)?.ok_or_else(|| {
        Error::new(Code::NotARepo, format!("{} isn't in a git repository", dir.display()))
            .help("Rift makes changes through git, so the folder has to be in a repository")
    })?;
    let whole = if let Some(path) = &f.patch {
        std::fs::read_to_string(path).map_err(|e| Error::new(Code::NoSuchFile, format!("can't read {path}: {e}")))?
    } else {
        let (_, m) = message_of(f)?;
        patch::of(&dir, &m)?
    };
    let picks = patch::picks(&whole, &f.only)?;
    let text = if picks.is_empty() { whole.clone() } else { patch::only(&whole, &picks) };
    if text.trim().is_empty() {
        return Err(Error::new(
            Code::BadMessage,
            if f.only.is_empty() { "that patch is empty".to_string() } else { format!("the patch has nothing for {}", f.only.join(", ")) },
        )
        .help("rift patch lists the files a patch touches"));
    }
    patch::apply(&repo, &text, f.reverse, true)?;
    if f.check {
        return Ok(json!({ "rift": 1, "kind": "applied", "checked": true, "root": repo.top.display().to_string(),
            "files": patch::files_in(&text), "undo": Value::Null, "error": Value::Null }));
    }
    patch::apply(&repo, &text, f.reverse, false)?;
    // The patch itself is the undo: applied backwards, it puts everything
    // back exactly. It goes in /tmp, which a restart is allowed to forget.
    let undo = patch::remember(&text)?;
    Ok(json!({
        "rift": 1,
        "kind": "applied",
        "checked": false,
        "reverse": f.reverse,
        "root": repo.top.display().to_string(),
        "files": patch::files_in(&text),
        "undo": undo.display().to_string(),
        "error": Value::Null,
    }))
}

/// A diff as a rift message, so a script or a tool can hand Rift a change
/// without touching the files. `--from` says who it is, which is the one
/// thing a message has to carry that a bare diff doesn't.
fn do_propose(f: &Flags) -> Result<Value> {
    let dir = run::folder(&f.root()?)?;
    let from = f
        .from
        .clone()
        .ok_or_else(|| Error::new(Code::BadArgs, "--from says who the change is from")
            .help("a name a person will read: \"Kiro\", \"the formatter\""))?;
    let text = match (&f.patch, &f.message) {
        (Some(path), _) => std::fs::read_to_string(path)
            .map_err(|e| Error::new(Code::NoSuchFile, format!("can't read {path}: {e}")))?,
        (None, Some(_)) => {
            let (_, m) = message_of(f)?;
            patch::of(&dir, &m)?
        }
        (None, None) => return Err(Error::new(Code::BadArgs, "--patch names the diff to send")
            .help("a unified diff; --message takes a rift message instead")),
    };
    if text.trim().is_empty() {
        return Err(Error::new(Code::BadMessage, "that diff is empty").help("a unified diff, as git writes one"));
    }
    let repo = scan::repo_at(&dir)?;
    let base = repo.as_ref().and_then(|r| r.head.clone());
    Ok(proto::change(&from, &dir.display().to_string(), f.note.as_deref(), base.as_deref(), &text))
}
