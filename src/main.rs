//! rift: reads what changed in a folder and writes it as JSON.
//!
//! The panel in Herdr draws; this does the reading, the parsing and later the
//! applying, so both sides stay simple and the hard parts can be tested
//! without a window. Run it in a terminal and it explains itself; run it from
//! a program and it answers in JSON.
//!
//!     rift scan --root DIR [--root DIR...] [--source worktree|commit --rev REV]
//!     rift diff --root DIR --path FILE [--source ...] [--context N] [--no-syntax]
//!     rift version
mod diff;
mod err;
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
  rift version

Options
  --source worktree   everything since the last commit (the default)
  --source commit --rev REV   one commit's own change
  --context N         lines of context around each change (3)
  --no-syntax         skip the colours
  --no-words          skip the marks on the words that changed
  --json              JSON even in a terminal
";

fn work(f: Flags) -> Result<Value> {
    match f.cmd.as_str() {
        "scan" => do_scan(&f),
        "diff" => do_diff(&f),
        "version" => Ok(json!({ "rift": 1, "kind": "version", "version": VERSION })),
        "help" => {
            print!("{HELP}");
            Ok(json!({ "rift": 1, "kind": "help", "version": VERSION }))
        }
        other => Err(Error::new(Code::BadArgs, format!("no such command: {other}"))
            .help("scan, diff or version; rift --help explains them")),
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
    let mut shown = 0usize;
    let mut truncated = false;
    for h in &hunks {
        if shown >= MAX_LINES {
            truncated = true;
            break;
        }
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
            if shown >= MAX_LINES {
                truncated = true;
                break;
            }
            shown += 1;
            let (text, cut) = clip(&line.text);
            let spans: &[syntax::Span] = if cut {
                &[]
            } else {
                match line.kind {
                    '-' => pick(&old_spans, line.old),
                    _ => pick(&new_spans, line.new),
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
        "hunks": out_hunks,
        "error": Value::Null,
    }))
}

/// A line's colours, by its number in that version of the file.
fn pick<'a>(spans: &'a Option<Vec<Vec<syntax::Span>>>, number: Option<u32>) -> &'a [syntax::Span] {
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
