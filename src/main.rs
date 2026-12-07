//! rift: reads what changed in a folder and writes it as JSON.
//!
//! The panel in Herdr draws; this does the reading, the parsing and later the
//! applying, so both sides stay simple and the hard parts can be tested
//! without a window. Run it in a terminal and it explains itself; run it from
//! a program and it answers in JSON.
//!
//!     rift scan --root DIR [--root DIR...] [--source diff|todo|staged|show --rev REV]
//!     rift diff --root DIR --path FILE [--source ...] [--context N] [--no-syntax]
//!     rift stage --root DIR --path FILE [--lines +N,-N] [--unstage]
//!     rift discard --root DIR --path FILE [--lines +N,-N]
//!     rift undo --root DIR --undo FILE
//!     rift check --message FILE
//!     rift patch --root DIR (--message FILE | --patch FILE)
//!     rift apply --root DIR --patch FILE [--only PATH] [--reverse] [--check]
//!     rift propose --root DIR --patch FILE --from NAME [--note TEXT]
//!     rift show --root DIR --path FILE [--lines A-B] [--context N]
//!     rift places --root DIR [--root DIR...] --text FILE
//!     rift grep --root DIR [--root DIR...] --find TEXT [--all]
//!     rift version
mod diff;
mod err;
mod patch;
mod proto;
mod review;
mod run;
mod scan;
mod syntax;
mod timing;

use err::{Code, Error, Result};
use run::need;
use scan::{File, Look, Repo, Source};
use serde_json::{json, Value};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Lines of one file's diff at most, so a 40 000-line change can't fill the
/// window's memory. The panel says when it happened.
const MAX_LINES: usize = 4000;
/// Characters of one line at most; the rest is cut and marked.
const MAX_COLS: usize = 2000;
/// Files bigger than this aren't coloured (the colouring reads them whole).
const MAX_COLOR: usize = 2 << 20;

fn main() {
    timing::mark("start");
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flags = Flags::parse(&args);
    // JSON unless a person is looking: a terminal gets the readable form.
    let as_json = match &flags {
        Ok(f) => f.json || !std::io::stdout().is_terminal(),
        Err(_) => !std::io::stdout().is_terminal(),
    };
    let out = flags.and_then(work);
    timing::mark("answer ready");
    match out {
        Ok(value) => {
            println!("{}", serde_json::to_string(&value).unwrap_or_else(|_| "{}".into()));
            timing::mark("written");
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
    /// (show) just these lines, A-B, with --context around them; (stage,
    /// discard) the lines picked, +N added and -N removed.
    lines: Option<String>,
    /// (places) the file holding the text to read places from.
    text: Option<String>,
    /// Every --path given (stage and discard take several).
    paths: Vec<String>,
    /// (stage) take the review back: unstage.
    unstage: bool,
    /// (undo) the undo a stage, an unstage or a throw-away answered with.
    undo: Option<String>,
    /// (grep) the text to find in the lines the changes add.
    find: Option<String>,
    /// (grep) every line the diffs show, not only the added ones.
    all: bool,
}

impl Flags {
    fn parse(args: &[String]) -> Result<Flags> {
        let mut f = Flags {
            cmd: String::new(),
            roots: Vec::new(),
            path: None,
            source: Source::Diff,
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
            lines: None,
            text: None,
            paths: Vec::new(),
            unstage: false,
            undo: None,
            find: None,
            all: false,
        };
        let mut rev: Option<String> = None;
        let mut kind = String::from("diff");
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
                "--path" => {
                    let v = value("--path")?;
                    f.paths.push(v.clone());
                    f.path = Some(v);
                }
                "--unstage" => f.unstage = true,
                "--undo" => f.undo = Some(value("--undo")?),
                "--find" => f.find = Some(value("--find")?),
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
                "--text" => f.text = Some(value("--text")?),
                "--lines" => f.lines = Some(value("--lines")?),
                "--reverse" => f.reverse = true,
                "--check" => f.check = true,
                "--all" => f.all = true,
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
            "diff" => Source::Diff,
            "todo" => Source::Todo,
            "staged" => Source::Staged,
            "show" => Source::Show(rev.unwrap_or_else(|| "HEAD".into())),
            other => {
                return Err(Error::new(Code::BadArgs, format!("no such source: {other}"))
                    .help("diff (everything not committed), todo (what's left to review: not staged), staged (what's reviewed) or show (one commit, --rev)"))
            }
        };
        if f.cmd.is_empty() {
            f.cmd = "help".into();
        }
        Ok(f)
    }

    /// (show) --lines as a range of lines.
    fn range(&self) -> Result<Option<(u32, u32)>> {
        let Some(v) = &self.lines else { return Ok(None) };
        line_range(v).map(Some).ok_or_else(|| {
            Error::new(Code::BadArgs, format!("--lines wants FIRST-LAST or one line, not {v}"))
                .help("counting from 1: --lines 10-20, or --lines 12")
        })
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

Reviewed is staged: what's in git's index is what you've reviewed.

  rift scan --root DIR [--root DIR...]     what changed, per folder
  rift diff --root DIR --path FILE         one file's diff, coloured
  rift stage --root DIR --path FILE        reviewed: stage it (--lines for some
                                           of its lines, --unstage to take it back)
  rift discard --root DIR --path FILE      throw away what isn't reviewed yet
                                           (--lines for some of its lines)
  rift undo --root DIR --undo FILE         put back what a stage or a discard did
  rift check --message FILE                is this a rift message?
  rift patch --root DIR --message FILE     what that message would change
  rift apply --root DIR --patch FILE       make the change (--reverse undoes it)
  rift propose --root DIR --patch FILE --from NAME     a diff as a rift message
  rift grep --root DIR --find TEXT         the added lines that have TEXT (--all:
                                           every line the diffs show)
  rift show --root DIR --path FILE         a file as it is now
  rift places --root DIR --text FILE       the file:line places some text names
  rift version

Options
  --source diff       everything not committed yet (the default)
  --source todo       what's left to review: what isn't staged
  --source staged     what's reviewed: the last commit against the index
  --source show --rev REV   one commit's own change (HEAD the last one)
  --context N         lines of context around each change (3)
  --no-syntax         skip the colours
  --no-words          skip the marks on the words that changed
  --json              JSON even in a terminal
  --lines +N,-N       (stage, discard) the lines: +N added, -N removed, A:B a
                      run; as --source numbers them (todo: the index's; staged:
                      +N the index's, -N the last commit's)
  --unstage           (stage) take the review back
  --undo FILE         (undo) what stage or discard answered with
  --only PATH         (apply) only this file of the patch, or PATH@2 for just
                      that file's second change; repeat it
  --check             (apply) would it land? change nothing
  --reverse           (apply) undo it
  --note TEXT         (propose) what the change is for
  --lines A-B         (show) just those lines, with --context around them
  --text FILE         (places) the text to read places from
  --find TEXT         (grep) the text to look for: a capital letter in it makes
                      it match case
  --all               (grep) every line the diffs show, removed and unchanged
                      ones too, each place saying which side it is on
";

fn work(f: Flags) -> Result<Value> {
    match f.cmd.as_str() {
        "scan" => do_scan(&f),
        "diff" => do_diff(&f),
        "check" => do_check(&f),
        "patch" => do_patch(&f),
        "apply" => do_apply(&f),
        "propose" | "wrap" => do_propose(&f),
        "show" => do_show(&f),
        "stage" => do_stage(&f),
        "discard" => do_discard(&f),
        "undo" => do_undo(&f),
        "grep" => do_grep(&f),
        "places" => do_places(&f),
        "version" => Ok(json!({ "rift": 1, "kind": "version", "version": VERSION })),
        "help" => {
            print!("{HELP}");
            Ok(json!({ "rift": 1, "kind": "help", "version": VERSION }))
        }
        other => Err(Error::new(Code::BadArgs, format!("no such command: {other}"))
            .help("scan, diff, stage, discard, undo, check, patch, apply, propose, grep, show, places or version; rift --help explains them")),
    }
}

// ---------------------------------------------------------------- scan

fn do_scan(f: &Flags) -> Result<Value> {
    if f.roots.is_empty() {
        return Err(Error::new(Code::BadArgs, "--root says which folder to read")
            .help("one --root per space; they are read in order"));
    }
    // Every folder at once: each is its own repository, so none waits.
    let source = &f.source;
    let roots = run::each(f.roots.iter().map(|given| move || scan_one(given, source)).collect());
    // A git too old for Rift is the whole run's refusal, not each folder's.
    if roots.iter().any(|r| r["error"]["code"] == "old_git") {
        run::gate()?;
    }
    Ok(json!({ "rift": 1, "kind": "scan", "roots": roots }))
}

/// One folder's answer. A folder that can't be read doesn't stop the others:
/// its own error travels with it, so the panel can show it on that row. Each
/// answer says which `--root` it is for as `given`, spelled as it was given:
/// `root` is the folder's real path, which can be spelled otherwise (on
/// macOS /tmp is /private/tmp, and a name's case is the disk's).
fn scan_one(given: &str, source: &Source) -> Value {
    let mut v = match scan_try(given, source) {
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
    };
    v["given"] = Value::from(given);
    v
}

fn scan_try(given: &str, source: &Source) -> Result<Value> {
    let dir = run::folder(given)?;
    let Some(look) = scan::look(&dir, source)? else {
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
    let Look { repo, files, commit, .. } = look;
    let add: u32 = files.iter().map(|f| f.add).sum();
    let del: u32 = files.iter().map(|f| f.del).sum();
    Ok(json!({
        "root": dir.display().to_string(),
        "ok": true,
        "repo": repo_json(&repo),
        "source": source_json(source),
        "commit": commit.map(|c| json!({
            "id": c.id, "short": c.short, "subject": c.subject, "author": c.author, "when": c.when, "parent": c.parent,
            "parents": c.parents,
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
        "staged": f.staged,
        "todo": f.todo,
        "changed": f.changed,
        "reviewed": f.reviewed,
        "index": f.index,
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
    let source = &f.source;
    let is_show = matches!(source, Source::Show(_));
    // The version compared to is the file on the disk, since the last commit
    // and in what's left; what's reviewed and a commit have git's.
    let on_disk = matches!(source, Source::Diff | Source::Todo);
    // Besides the listing, one file needs its diff, (since the last commit)
    // the two review diffs its lines' flags come from, and the versions git
    // has for the colours. All of it starts at once, guessed for a file that
    // isn't a rename; a rename's reads run again below with its old name.
    let lit = scan::literal(&path);
    let more = |base: &str| -> Vec<Vec<String>> {
        let mut v = vec![scan::file_diff_args(source, base, &path, None, f.context)];
        if matches!(source, Source::Diff) {
            v.push(review::diff_args("A", base, &[lit.as_str()]));
            v.push(review::diff_args("B", base, &[lit.as_str()]));
        }
        if f.syntax {
            let (old, new) = scan::version_args(source, base, &path, &path);
            v.extend(old);
            v.extend(new);
        }
        v
    };
    // The file as it is now needs no git at all: it is read and coloured
    // while git answers (right when the folder is the top; checked below),
    // and the colouring stops at the last line the diff turns out to need.
    let limit = std::sync::atomic::AtomicUsize::new(usize::MAX);
    let until = |n: usize| n >= limit.load(std::sync::atomic::Ordering::Relaxed);
    std::thread::scope(|s| -> Result<Value> {
        let _stop = Stop(&limit);
        let early = s.spawn(|| {
            if !f.syntax || !on_disk {
                return None;
            }
            let text = std::fs::read(dir.join(&path)).ok().and_then(scan::text_of)?;
            let spans = syntax::highlight_until(&path, &text, MAX_COLOR, &until);
            Some((text, spans))
        });
        let (look, mut outs) = scan::look_with(&dir, source, &more)?.ok_or_else(|| {
            Error::new(Code::NotARepo, format!("{} isn't in a git repository", dir.display()))
                .help("in a folder that isn't a repository, changes come in through Rift itself")
        })?;
        let repo = &look.repo;
        let top = &repo.top;
        let file = changed_file(&look, source, &path)?;
        let old_name = file.old_path.as_deref().unwrap_or(&file.path);
        // A rename: its diff, its A and its old version are read by both names.
        if let Some(old) = &file.old_path {
            let mut b = run::Batch::new();
            b.add(top, &scan::file_diff_args(source, &repo.base, &path, Some(old), f.context));
            if matches!(source, Source::Diff) {
                let paths = review::flag_paths(&file);
                b.add(top, &review::diff_args("A", &repo.base, &paths.iter().map(String::as_str).collect::<Vec<_>>()));
            }
            let old_version = f.syntax.then(|| scan::version_args(source, &repo.base, &path, old).0).flatten();
            if let Some(args) = &old_version {
                b.add(top, args);
            }
            let mut again = b.run().into_iter();
            outs[0] = again.next().unwrap();
            if matches!(source, Source::Diff) {
                outs[1] = again.next().unwrap();
            }
            if old_version.is_some() {
                let at = if matches!(source, Source::Diff) { 3 } else { 1 };
                outs[at] = again.next().unwrap();
            }
        }
        let mut outs = outs.into_iter();
        let mut next = || outs.next().expect("every read answers");
        // The diff itself. An untracked file isn't in the repository at all,
        // so git has nothing to compare: its own text is the whole change.
        let diff_out = next();
        let text = if file.untracked {
            scan::added_whole(&top.join(&file.path), &file.path)
        } else {
            need(diff_out?, if is_show { "git show" } else { "git diff" }, top)?.text()
        };
        // Since the last commit, each changed line says whether it's reviewed
        // (staged); what's left to review isn't, by what it is; a commit is done.
        let flags = match source {
            Source::Diff => {
                let (a, b) = (next(), next());
                Some(if file.untracked {
                    review::flags(&file, &[], &[])
                } else {
                    let a = need(a?, "git diff", top)?;
                    let b = need(b?, "git diff", top)?;
                    review::flags(&file, &a.out, &b.out)
                })
            }
            _ => None,
        };
        let hunks = diff::parse(&text);
        // The last line of each version the hunks name: the colours of what
        // comes after are never asked for.
        let (old_last, new_last) = hunks.iter().flat_map(|h| h.lines.iter()).fold((0usize, 0usize), |(o, n), l| {
            (o.max(l.old.unwrap_or(0) as usize), n.max(l.new.unwrap_or(0) as usize))
        });
        limit.store(new_last, std::sync::atomic::Ordering::Relaxed);
        let early = early.join().expect("the colouring panicked");
        // The colours come from the file as a whole, not from the diff: a quote
        // or a comment that opened higher up decides what the lines below are.
        // Either version can be missing (a file just added, or just deleted).
        let (has_old, has_new) = scan::has_versions(repo, source, &file);
        let (old_text, new_text, early_spans) = if f.syntax {
            let old_out = next();
            let old_text = if has_old { scan::shown(old_out) } else { None };
            let (new_text, early_spans) = match (source, early) {
                (Source::Show(_) | Source::Staged, _) => {
                    let out = next();
                    (if has_new { scan::shown(out) } else { None }, None)
                }
                (_, Some((text, spans))) if top == &dir => (if has_new { Some(text) } else { None }, spans),
                _ => (if has_new { std::fs::read(top.join(&file.path)).ok().and_then(scan::text_of) } else { None }, None),
            };
            (old_text, new_text, early_spans)
        } else {
            (None, None, None)
        };
        let (old_spans, new_spans) = std::thread::scope(|s| {
            let old = s.spawn(|| old_text.as_deref().and_then(|t| syntax::highlight_until(old_name, t, MAX_COLOR, &|n| n >= old_last)));
            let new = match (early_spans, &new_text) {
                (Some(spans), Some(_)) => Some(spans),
                (_, Some(t)) => syntax::highlight_until(&file.path, t, MAX_COLOR, &|n| n >= new_last),
                _ => None,
            };
            (old.join().expect("the colouring panicked"), new)
        });
        diff_json(f, &dir, &look, &file, &text, &hunks, flags.as_ref(), old_spans.as_ref(), new_spans.as_ref())
    })
}

/// Tells a colouring that runs alongside to stop, when its answer went out
/// of use (an error on the way), so nobody waits for colours nobody wants.
struct Stop<'a>(&'a std::sync::atomic::AtomicUsize);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(0, std::sync::atomic::Ordering::Relaxed);
    }
}

/// `rift diff`'s answer, from everything read.
#[allow(clippy::too_many_arguments)]
fn diff_json(
    f: &Flags,
    dir: &Path,
    look: &Look,
    file: &File,
    text: &str,
    hunks: &[diff::Hunk],
    flags: Option<&review::Flags>,
    old_spans: Option<&Vec<Vec<syntax::Span>>>,
    new_spans: Option<&Vec<Vec<syntax::Span>>>,
) -> Result<Value> {
    let source = &f.source;
    let language = syntax::language(&file.path);
    let mut out_hunks = Vec::new();
    let mut budget = MAX_LINES;
    let mut truncated = false;
    for h in hunks {
        if budget == 0 {
            truncated = true;
            break;
        }
        let before = budget;
        let mut lines = lines_json(h, f, old_spans, new_spans, &mut budget);
        for (l, raw) in lines.iter_mut().zip(h.lines.iter()) {
            l["reviewed"] = match (source, flags) {
                (Source::Diff, Some(fl)) => fl.reviewed(raw.kind, raw.old, raw.new).map(Value::from).unwrap_or(Value::Null),
                (Source::Todo, _) if raw.kind == '+' || raw.kind == '-' => Value::from(false),
                // What's staged is reviewed, every line of it.
                (Source::Staged, _) if raw.kind == '+' || raw.kind == '-' => Value::from(true),
                _ => Value::Null,
            };
        }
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
        "repo": repo_json(&look.repo),
        "source": source_json(source),
        "file": file_json(file),
        "language": language,
        // Binary as git says it (numstat's "-", or its "Binary files differ"),
        // so an empty new file is an empty file, not a binary one.
        "binary": file.binary || (out_hunks.is_empty() && text.contains("Binary files ")),
        "truncated": truncated,
        // The diff itself, so the panel can send this file's change on
        // without asking again.
        "patch": text,
        "hunks": out_hunks,
        "error": Value::Null,
    }))
}

/// FILE as SOURCE has it among the changed files, or why it isn't one.
fn changed_file(look: &Look, source: &Source, path: &str) -> Result<File> {
    look.files.iter().find(|x| x.path == path).cloned().ok_or_else(|| {
        Error::new(
            Code::NoSuchFile,
            match source {
                Source::Todo => format!("nothing is left to review in {path}"),
                Source::Staged => format!("nothing in {path} is staged"),
                _ => format!("nothing changed in {path}"),
            },
        )
        .help("rift scan lists the files that did")
        .at(look.repo.top.display().to_string())
    })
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
                "answered": p.answer().is_some() || p.note.is_some(),
            })).collect::<Vec<_>>(),
        }),
        proto::Message::Change { from, root, note, base, diff } => json!({
            "rift": 1, "kind": "check", "message": "change",
            "from": from, "root": root, "note": note, "base": base,
            "files": patch::files_in(&diff), "lines": diff.lines().count(),
        }),
    })
}

/// The folder a change's paths are against: the repository's top when the
/// folder is in one (git writes paths from there, and so does `rift scan`),
/// else the folder itself, since a change can land in a folder that isn't a
/// repository too (git apply works there, like patch).
fn base_of(dir: &Path) -> Result<PathBuf> {
    Ok(scan::top_of(dir)?.unwrap_or_else(|| dir.to_path_buf()))
}

fn read_file(path: &str) -> Result<String> {
    std::fs::read_to_string(path).map_err(|e| Error::new(Code::NoSuchFile, format!("can't read {path}: {e}")))
}

/// Where a message's place is in the file now: at its lines, moved (found by
/// its text), changed (not there any more), twice (no telling which), or
/// missing (no such file).
fn place_json(base: &std::path::Path, p: &proto::Place) -> Value {
    let (state, at) = match patch::read_place(base, &p.file) {
        Err(_) => ("missing", Value::Null),
        Ok(text) => {
            let lines = patch::split(&text);
            match patch::find(&lines, p) {
                patch::Found::Here(a, b) => ("here", json!([a, b])),
                patch::Found::Moved(a, b) => ("moved", json!([a, b])),
                patch::Found::Gone => ("changed", Value::Null),
                patch::Found::Twice(_) => ("twice", Value::Null),
            }
        }
    };
    json!({
        "file": p.file,
        "lines": [p.first, p.last],
        "at": at,
        "state": state,
        "note": p.note,
        "answered": p.answer().is_some(),
    })
}

/// What a message or a patch would change, as a diff taken apart the same way
/// `rift diff` takes one apart, so the panel can show it before anybody says
/// yes. Nothing is changed here. A message that changes nothing (its places
/// only point at lines, maybe with a note on them) answers with no files and
/// its places, for the panel to open.
fn do_patch(f: &Flags) -> Result<Value> {
    let dir = run::folder(&f.root()?)?;
    let base = base_of(&dir)?;
    // What the message says about itself: who it is from, what it is for, and
    // where each of its places is now, with any remark on it. The panel shows
    // these above the diff, and keeps none of them.
    let mut from = Value::Null;
    let mut note = Value::Null;
    let mut against = Value::Null;
    let mut places: Vec<Value> = Vec::new();
    let text = if let Some(path) = &f.patch {
        read_file(path)?
    } else {
        let (_, m) = message_of(f)?;
        match &m {
            proto::Message::Change { from: who, note: why, base: rev, .. } => {
                from = who.clone().map(Value::from).unwrap_or(Value::Null);
                note = why.clone().map(Value::from).unwrap_or(Value::Null);
                against = rev.clone().map(Value::from).unwrap_or(Value::Null);
            }
            proto::Message::Code { places: list } => {
                places = list.iter().map(|p| place_json(&base, p)).collect();
            }
        }
        patch::of(&base, &m)?
    };
    // Counted the way it will be applied, so what the panel shows is what
    // lands.
    let text = patch::recount(&text);
    // A remark is shown where its lines are now, when they can be found.
    let notes: Vec<Value> = places
        .iter()
        .filter(|p| !p["note"].is_null())
        .map(|p| json!({
            "file": p["file"],
            "lines": if p["at"].is_null() { p["lines"].clone() } else { p["at"].clone() },
            "note": p["note"],
            "state": p["state"],
        }))
        .collect();
    if text.trim().is_empty() && places.is_empty() {
        return Err(Error::new(Code::BadMessage, "that patch is empty").help("a unified diff, as git writes one"));
    }
    let files = patch::files_in(&text);
    // Would it land? git says, before anything is changed.
    let (lands, why) = if text.trim().is_empty() {
        (false, Value::Null)
    } else {
        match patch::apply(&base, &text, false, true) {
            Ok(_) => (true, Value::Null),
            Err(e) => (false, e.json()),
        }
    };
    Ok(json!({
        "rift": 1,
        "kind": "patch",
        "root": dir.display().to_string(),
        // What the paths are from: the repository's top, or the folder.
        "top": base.display().to_string(),
        "from": from,
        "note": note,
        "base": against,
        "places": places,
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
/// single changes) out, `--check` changes nothing and `--reverse` puts a
/// change back. In a repository the change goes in at its top; in a folder
/// that isn't one, in the folder itself.
fn do_apply(f: &Flags) -> Result<Value> {
    let dir = run::folder(&f.root()?)?;
    let base = base_of(&dir)?;
    let whole = if let Some(path) = &f.patch {
        read_file(path)?
    } else {
        let (_, m) = message_of(f)?;
        let text = patch::of(&base, &m)?;
        if let (true, proto::Message::Code { places }) = (text.is_empty(), &m) {
            return Err(patch::nothing_in(places));
        }
        text
    };
    // Counted the way rift patch counted it, so --only's "file@2" means the
    // change it showed as the second, and the undo kept is what went in.
    let whole = patch::recount(&whole);
    let picks = patch::picks(&whole, &f.only)?;
    let text = if picks.is_empty() { whole.clone() } else { patch::only(&whole, &picks) };
    if text.trim().is_empty() {
        return Err(Error::new(
            Code::BadMessage,
            if f.only.is_empty() { "that patch is empty".to_string() } else { format!("the patch has nothing for {}", f.only.join(", ")) },
        )
        .help("rift patch lists the files a patch touches"));
    }
    if f.check {
        patch::apply(&base, &text, f.reverse, true)?;
        return Ok(json!({ "rift": 1, "kind": "applied", "checked": true, "root": base.display().to_string(),
            "files": patch::files_in(&text), "undo": Value::Null, "error": Value::Null }));
    }
    // git apply checks the whole patch before it writes a byte, so a run is
    // all or nothing on its own: no separate --check first.
    patch::apply(&base, &text, f.reverse, false)?;
    // The patch itself is the undo: applied backwards, it puts everything
    // back exactly. It goes in /tmp, which a restart is allowed to forget.
    let undo = patch::remember(&text)?;
    Ok(json!({
        "rift": 1,
        "kind": "applied",
        "checked": false,
        "reverse": f.reverse,
        "root": base.display().to_string(),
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
    let repo = scan::repo_at(&dir)?;
    let text = match (&f.patch, &f.message) {
        (Some(path), _) => std::fs::read_to_string(path)
            .map_err(|e| Error::new(Code::NoSuchFile, format!("can't read {path}: {e}")))?,
        (None, Some(_)) => {
            let (_, m) = message_of(f)?;
            let top = repo.as_ref().map(|r| r.top.clone()).unwrap_or_else(|| dir.clone());
            patch::of(&top, &m)?
        }
        (None, None) => return Err(Error::new(Code::BadArgs, "--patch names the diff to send")
            .help("a unified diff; --message takes a rift message instead")),
    };
    if text.trim().is_empty() {
        return Err(Error::new(Code::BadMessage, "that diff is empty").help("a unified diff, as git writes one"));
    }
    let base = repo.as_ref().and_then(|r| r.head.clone());
    Ok(proto::change(&from, &dir.display().to_string(), f.note.as_deref(), base.as_deref(), &text))
}

// ---------------------------------------------------------------- show and places

/// "10-20", "10–20" or "12": a range of lines, counting from 1.
fn line_range(v: &str) -> Option<(u32, u32)> {
    let v = v.trim();
    let (a, b) = match v.split_once(['-', '\u{2013}', ':']) {
        Some((a, b)) => (a.trim().parse::<u32>().ok()?, b.trim().parse::<u32>().ok()?),
        None => {
            let n = v.parse::<u32>().ok()?;
            (n, n)
        }
    };
    if a == 0 || b < a {
        return None;
    }
    Some((a, b))
}

/// A path inside the folder: not absolute, no `..` in it.
fn inside(path: &str) -> Result<()> {
    if path.is_empty() || path.starts_with('/') || path.split('/').any(|p| p == "..") {
        return Err(Error::new(Code::BadArgs, format!("that path leads outside the folder: {path}"))
            .help("a path inside it, with no .. in it"));
    }
    Ok(())
}

/// One file as it is now, or the lines of it around a place, taken apart the
/// way `rift diff` takes a diff apart (every line unchanged), so the panel
/// draws it the same way and its lines can be picked like a diff's. Any
/// folder will do: no repository needed.
fn do_show(f: &Flags) -> Result<Value> {
    let path = f.path.clone().ok_or_else(|| Error::new(Code::BadArgs, "--path says which file to show"))?;
    inside(&path)?;
    let dir = run::folder(&f.root()?)?;
    // The file is read (and coloured) while git says where the top is: the
    // right file already when the folder is the top, which it mostly is.
    // Nothing after the last line shown is asked about, so nothing after it
    // is coloured.
    let last = match f.range()? {
        Some((_, b)) => b.saturating_add(f.context) as usize,
        None => MAX_LINES,
    };
    let (top, early) = std::thread::scope(|s| {
        let early = s.spawn(|| file_now(&dir, &path, f, last));
        (scan::top_of(&dir), early.join().expect("the colouring panicked"))
    });
    let base = top?.unwrap_or_else(|| dir.clone());
    let (bytes, binary, text, spans) = if base == dir { early? } else { file_now(&base, &path, f, last)? };
    let all = if binary { Vec::new() } else { patch::split(&text) };
    let total = all.len() as u32;
    let (mut from, mut to) = match f.range()? {
        Some((a, b)) => {
            if a > total {
                return Err(Error::new(Code::BadArgs, format!("{path} has {total} lines, so line {a} isn't there"))
                    .help("the file changed: read it again")
                    .at(base.display().to_string()));
            }
            (a.saturating_sub(f.context).max(1), b.saturating_add(f.context).min(total))
        }
        None => (1, total),
    };
    let mut truncated = false;
    if total > 0 && to - from + 1 > MAX_LINES as u32 {
        to = from + MAX_LINES as u32 - 1;
        truncated = true;
    }
    if total == 0 {
        from = 0;
        to = 0;
    }
    drop(bytes);
    let mut hunks = Vec::new();
    if total > 0 {
        let len = to - from + 1;
        let lines = (from..=to)
            .map(|n| diff::Line { kind: ' ', old: Some(n), new: Some(n), text: all[n as usize - 1].to_string() })
            .collect();
        let h = diff::Hunk {
            header: format!("@@ -{from},{len} +{from},{len} @@"),
            section: String::new(),
            old_start: from,
            old_lines: len,
            new_start: from,
            new_lines: len,
            lines,
        };
        let mut budget = usize::MAX;
        hunks.push(json!({
            "header": h.header,
            "section": h.section,
            "old_start": h.old_start,
            "old_lines": h.old_lines,
            "new_start": h.new_start,
            "new_lines": h.new_lines,
            "lines": lines_json(&h, f, spans.as_ref(), spans.as_ref(), &mut budget),
        }));
    }
    Ok(json!({
        "rift": 1,
        "kind": "show",
        "root": dir.display().to_string(),
        "top": base.display().to_string(),
        "path": path,
        "file": { "path": path, "old_path": Value::Null, "status": " ", "add": 0, "del": 0, "binary": binary },
        "language": syntax::language(&path),
        "lines": total,
        "binary": binary,
        "truncated": truncated,
        "patch": Value::Null,
        "hunks": hunks,
        "error": Value::Null,
    }))
}

/// PATH under BASE as it is now: its bytes, whether it's binary, its text,
/// and its colours (when asked for, and it's text) up to line LAST.
#[allow(clippy::type_complexity)]
fn file_now(base: &Path, path: &str, f: &Flags, last: usize) -> Result<(Vec<u8>, bool, String, Option<Vec<Vec<syntax::Span>>>)> {
    let full = base.join(path);
    if full.is_dir() {
        return Err(Error::new(Code::NoSuchFile, format!("{path} is a folder")).at(base.display().to_string()));
    }
    let bytes = std::fs::read(&full).map_err(|e| {
        Error::new(Code::NoSuchFile, format!("can't read {path}: {e}")).at(base.display().to_string())
    })?;
    let binary = bytes.iter().take(8000).any(|&b| b == 0);
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let spans = if f.syntax && !binary { syntax::highlight_until(path, &text, MAX_COLOR, &|n| n >= last) } else { None };
    Ok((bytes, binary, text, spans))
}

/// The places a piece of text names, the way agents and tools write them:
/// `src/app.ts:12`, `src/app.ts:12-20`, `src/app.ts:12:5`, or a link's
/// `src/app.ts#L12-L20`. A place is kept only when that file is in one of
/// the folders; the rest of its line is its note. This is how an agent's
/// reply about the code becomes places the panel can open, with nothing
/// for the agent to learn.
fn do_places(f: &Flags) -> Result<Value> {
    let path = f.text.clone().ok_or_else(|| Error::new(Code::BadArgs, "--text names the file holding the text"))?;
    let text = read_file(&path)?;
    if f.roots.is_empty() {
        return Err(Error::new(Code::BadArgs, "--root says which folder the places are in"));
    }
    // Every folder's top at once.
    let found = run::each(
        f.roots
            .iter()
            .map(|r| {
                move || -> Result<(PathBuf, PathBuf)> {
                    let dir = run::folder(r)?;
                    let base = base_of(&dir)?;
                    Ok((dir, base))
                }
            })
            .collect(),
    );
    let bases = found.into_iter().collect::<Result<Vec<_>>>()?;
    let mut out: Vec<Value> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in text.lines() {
        let found = spots(line);
        if found.is_empty() {
            continue;
        }
        // Each place is the first of its names that is a file in one of the
        // folders; the note is the line without the places as they were
        // written.
        let mut placed: Vec<(Spot, (String, String, String))> = Vec::new();
        for s in found {
            let Some((at, hit)) = s.names.iter().find_map(|(name, at)| locate(&bases, name).map(|hit| (*at, hit))) else { continue };
            placed.push((Spot { names: vec![(String::new(), at)], ..s }, hit));
        }
        let note = note_of(line, &placed.iter().map(|(s, _)| s).cloned().collect::<Vec<_>>());
        for (s, (dir, top, rel)) in placed {
            if !seen.insert((dir.clone(), rel.clone(), s.first, s.last)) {
                continue;
            }
            out.push(json!({
                "root": dir,
                "top": top,
                "file": rel,
                "lines": [s.first, s.last],
                "note": note,
            }));
        }
    }
    Ok(json!({ "rift": 1, "kind": "places", "places": out, "error": Value::Null }))
}

/// One `file:line` in a line of text: the names it may be read as (the
/// longest first, each with where it starts in the line), its lines, and
/// where it ends.
#[derive(Debug, Clone, PartialEq)]
struct Spot {
    names: Vec<(String, usize)>,
    first: u32,
    last: u32,
    end: usize,
}

impl Spot {
    fn start(&self) -> usize {
        self.names.first().map(|(_, at)| *at).unwrap_or(self.end)
    }
}

/// Where a word of text ends: at a space or one of the characters that
/// wrap a name rather than belong to it.
fn stops(c: char) -> bool {
    c.is_whitespace() || "`'\"()[]<>,;|*".contains(c)
}

/// The `file:line` places in one line of text. A name may have spaces in it
/// (`my file.ts:12`), so each place also offers the words before it, up to
/// three, as longer names; the first that is a file in a folder is the one.
fn spots(line: &str) -> Vec<Spot> {
    let mut out = Vec::new();
    let mut words: Vec<(usize, usize)> = Vec::new();
    let mut from: Option<usize> = None;
    // Walked by characters, so a separator that takes several bytes (a
    // no-break space) can't put an offset inside a character.
    let mut chars = line.char_indices().chain(std::iter::once((line.len(), ' '))).peekable();
    while let Some((i, c)) = chars.next() {
        if !stops(c) {
            from.get_or_insert(i);
            continue;
        }
        let Some(start) = from.take() else { continue };
        // A Python traceback's frame: `File "app.py", line 12, in f`.
        if &line[start..i] == "File" {
            if let Some((file, n, end)) = python_frame(line, i) {
                out.push(Spot { names: vec![(file, start)], first: n, last: n, end });
                while chars.peek().is_some_and(|&(j, _)| j < end) {
                    chars.next();
                }
                continue;
            }
        }
        let mut word = line[start..i].trim_end_matches(['.', ':', '!', '?']);
        let mut end = start + word.len();
        // `app.ts(12,5)`: a name with its line (and column) in brackets.
        if c == '(' {
            if let Some(close) = line[i..].find(')') {
                let inner = &line[i + 1..i + close];
                if !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit() || c == ',') && !word.is_empty() {
                    let numbers = inner.split(',').next().unwrap_or("");
                    if numbers.chars().all(|c| c.is_ascii_digit()) {
                        let joined = format!("{word}:{numbers}");
                        if let Some((file, first, last)) = spot(&joined) {
                            let names = with_words_before(line, &words, start, &file);
                            out.push(Spot { names, first, last, end: i + close + 1 });
                            while chars.peek().is_some_and(|&(j, _)| j <= i + close) {
                                chars.next();
                            }
                            words.push((start, end));
                            continue;
                        }
                    }
                }
            }
        }
        if word.is_empty() {
            continue;
        }
        if word.contains("://") {
            words.push((start, end));
            continue;
        }
        if let Some((file, first, last)) = spot(word) {
            let names = with_words_before(line, &words, start, &file);
            out.push(Spot { names, first, last, end });
        } else {
            // A trailing stop that was trimmed is still part of the gap.
            word = &line[start..i];
            end = start + word.len();
        }
        words.push((start, end));
    }
    out
}

/// A Python traceback's frame, after its word `File` (which ends at I):
/// ` "NAME", line N`, as Python writes each one (`File "app.py", line 12,
/// in f`, and a syntax error's `File "app.py", line 12`). The name is what
/// the quotes hold, spaces and all: the format says it is a file, so it
/// needs no dot or slash, but an empty one, a Windows path and line 0 are
/// no place, as in the other forms. Then its line, and where the number
/// ends (a letter right after it makes it no line number of Python's).
fn python_frame(line: &str, i: usize) -> Option<(String, u32, usize)> {
    const LINE: &str = "\", line ";
    let rest = line[i..].strip_prefix(" \"")?;
    let close = rest.find(LINE)?;
    let name = &rest[..close];
    let after = &rest[close + LINE.len()..];
    let digits = after.find(|c: char| !c.is_ascii_digit()).unwrap_or(after.len());
    if name.is_empty() || name.contains('\\') || after[digits..].starts_with(char::is_alphanumeric) {
        return None;
    }
    let n = after[..digits].parse::<u32>().ok().filter(|&n| n > 0)?;
    Some((name.to_string(), n, i + " \"".len() + close + LINE.len() + digits))
}

/// FILE as written at START, and with each of the (up to three) words
/// right before it, one space between, as longer names: the longest first.
fn with_words_before(line: &str, words: &[(usize, usize)], start: usize, file: &str) -> Vec<(String, usize)> {
    let mut names = vec![(file.to_string(), start)];
    let mut at = start;
    for &(ws, we) in words.iter().rev().take(3) {
        // Only words a single space away, and that look like part of a name.
        if &line[we..at] != " " || line[ws..we].chars().any(|c| c == ':' || c == '\\') {
            break;
        }
        at = ws;
        names.push((format!("{}{}", &line[ws..start], file), ws));
    }
    names.reverse();
    names
}

/// "src/app.ts:12", "src/app.ts:12-20", "src/app.ts:12:5", "src/app.ts#L12-L20",
/// "odd:name.ts:12" (the first colon that leaves line numbers after it).
fn spot(word: &str) -> Option<(String, u32, u32)> {
    if let Some((file, rest)) = word.split_once("#L") {
        return place_in(file, &rest.replace("-L", "-"));
    }
    word.match_indices(':').find_map(|(at, _)| place_in(&word[..at], &word[at + 1..].replace("..", "-")))
}

/// FILE with REST ("12", "12-20", "12:5" (a column), "12:5-20:1") after
/// it, when FILE looks like one: a dot or a slash in its name, nothing odd.
fn place_in(file: &str, rest: &str) -> Option<(String, u32, u32)> {
    if file.is_empty() || !(file.contains('.') || file.contains('/')) || file.contains('\\') {
        return None;
    }
    if file.chars().all(|c| c == '.' || c == '/') {
        return None;
    }
    let mut nums = rest.split(['-', '\u{2013}']);
    let first = nums.next()?.split(':').next()?.parse::<u32>().ok()?;
    let last = match nums.next() {
        Some(b) => b.split(':').next()?.parse::<u32>().ok()?,
        None => first,
    };
    if nums.next().is_some() || first == 0 {
        return None;
    }
    Some((file.to_string(), first, last.max(first)))
}

/// The rest of a line once its places are out: what it says about them.
fn note_of(line: &str, found: &[Spot]) -> Value {
    let mut rest = String::new();
    let mut at = 0usize;
    for s in found {
        if s.start() >= at && s.start() <= line.len() {
            rest.push_str(&line[at..s.start()]);
            at = s.end.min(line.len());
        }
    }
    rest.push_str(&line[at.min(line.len())..]);
    // A Markdown link whose target was the place: "[the export]()" reads as
    // "the export".
    while let Some(i) = rest.find("]()") {
        match rest[..i].rfind('[') {
            Some(j) => {
                rest.replace_range(i..i + 3, "");
                rest.replace_range(j..j + 1, "");
            }
            None => rest.replace_range(i..i + 3, ""),
        }
    }
    let rest = rest.replace("``", "").replace(" ,", ",").replace(" .", ".");
    // Markdown's list marks, the dashes and colons that join a place to its
    // words, and the backticks and brackets left around it; but a bracket
    // at the end that closes one the note opened is the note's own
    // (`at Object.<anonymous>`, `(twice)`).
    let junk = |c: char| c.is_whitespace() || "-*\u{2014}\u{2013}:`()[]<>,;|#".contains(c);
    let clean = trim_end_but_brackets(rest.trim_start_matches(junk), &junk);
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ").replace(" ,", ",");
    if clean.is_empty() {
        Value::Null
    } else {
        Value::from(clean)
    }
}

/// TEXT without the JUNK at its end, but for a closing bracket (`)`, `]`,
/// `>`) that closes one opened before the end's junk, so with words between
/// them: that one is part of what the text says (a stack frame's `at
/// Object.<anonymous>`, a remark's `(twice)`). A pair with nothing in it,
/// or junk alone, is junk too. Brackets pair up as they nest, each kind on
/// its own, from the start of TEXT (one pass, however long the line).
fn trim_end_but_brackets<'a>(text: &'a str, junk: &dyn Fn(char) -> bool) -> &'a str {
    let Some((last, c)) = text.char_indices().rev().find(|&(_, c)| !junk(c)) else { return "" };
    let words_end = last + c.len_utf8();
    let mut opened: [Vec<usize>; 3] = Default::default();
    let mut end = words_end;
    for (i, c) in text.char_indices() {
        let (kind, opens) = match c {
            '(' => (0, true),
            ')' => (0, false),
            '[' => (1, true),
            ']' => (1, false),
            '<' => (2, true),
            '>' => (2, false),
            _ => continue,
        };
        if opens {
            opened[kind].push(i);
        } else if opened[kind].pop().is_some_and(|at| at < words_end) && i >= words_end {
            end = i + 1;
        }
    }
    &text[..end]
}

/// Which folder holds FILE, and its path inside that folder's top. A path
/// that starts with the folder itself is made relative; `./`, `a/` and `b/`
/// (what a diff puts in front) are tried without.
fn locate(bases: &[(std::path::PathBuf, std::path::PathBuf)], file: &str) -> Option<(String, String, String)> {
    for (dir, base) in bases {
        let mut tries: Vec<String> = Vec::new();
        let given = file.trim_start_matches("./");
        if given.starts_with('/') {
            // A whole path: its real one, so a link on the way (macOS's /var
            // is /private/var) doesn't hide that it is in the folder.
            if let Ok(real) = std::path::Path::new(given).canonicalize() {
                if let Ok(rel) = real.strip_prefix(base) {
                    tries.push(rel.display().to_string());
                }
            }
        } else {
            tries.push(given.to_string());
            for pre in ["a/", "b/"] {
                if let Some(rel) = given.strip_prefix(pre) {
                    tries.push(rel.to_string());
                }
            }
            // From a subfolder: the path may be relative to it.
            if let Ok(sub) = dir.strip_prefix(base) {
                let sub = sub.display().to_string();
                if !sub.is_empty() {
                    tries.push(format!("{sub}/{given}"));
                }
            }
        }
        for rel in tries {
            if inside(&rel).is_ok() && base.join(&rel).is_file() {
                return Some((dir.display().to_string(), base.display().to_string(), rel));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grep_reads_each_source_as_rift_diff_does_and_a_file_added_with_n_as_not_in_the_index() {
        let has = |args: &[String], a: &str| args.iter().any(|x| x == a);
        for source in [Source::Diff, Source::Todo, Source::Staged, Source::Show("HEAD~1".into())] {
            let args = grep_args(&source, "HEAD", "-U3");
            // Nearby changes as hunks of their own, git's own diff of the
            // lines, the context asked for.
            for a in ["--inter-hunk-context=0", "--no-ext-diff", "--no-textconv", "--no-color", "-U3", "--src-prefix=a/", "--dst-prefix=b/"] {
                assert!(has(&args, a), "{source:?} {a}: {args:?}");
            }
            // The two that compare the index (and never the diff from the last
            // commit to the files, where a git before 2.19 would leave the
            // file out).
            assert_eq!(has(&args, scan::ITA), matches!(source, Source::Todo | Source::Staged), "{source:?}: {args:?}");
        }
        assert_eq!(grep_args(&Source::Staged, "HEAD", "-U0")[..5], ["diff", "--cached", scan::ITA, "HEAD", "-M"]);
        assert_eq!(grep_args(&Source::Show("abc".into()), "HEAD", "-U0")[..5], ["show", "--format=", scan::FIRST_PARENT, "-M", "abc"]);
    }

    #[test]
    fn reads_a_range_of_lines() {
        assert_eq!(line_range("10-20"), Some((10, 20)));
        assert_eq!(line_range("12"), Some((12, 12)));
        assert_eq!(line_range("10\u{2013}20"), Some((10, 20)));
        assert_eq!(line_range("0"), None);
        assert_eq!(line_range("20-10"), None);
        assert_eq!(line_range("x"), None);
    }

    #[test]
    fn finds_the_places_a_line_of_text_names() {
        let at = |line: &str| spots(line).into_iter().map(|s| (s.names.last().unwrap().0.clone(), s.first, s.last)).collect::<Vec<_>>();
        assert_eq!(at("see src/app.ts:12 for it"), vec![("src/app.ts".into(), 12, 12)]);
        assert_eq!(at("- `src/parse.rs:10-14` \u{2014} off by one"), vec![("src/parse.rs".into(), 10, 14)]);
        assert_eq!(at("main.rs:3:7: error"), vec![("main.rs".into(), 3, 3)]);
        assert_eq!(at("[x](src/a.rs#L5-L9)"), vec![("src/a.rs".into(), 5, 9)]);
        assert_eq!(at("two: a.rs:1, b/c.rs:2."), vec![("a.rs".into(), 1, 1), ("b/c.rs".into(), 2, 2)]);
        assert_eq!(at("lib.rs:4..9"), vec![("lib.rs".into(), 4, 9)], "Rust's own way of writing a range");
        // A separator that takes several bytes doesn't throw the offsets off.
        let odd = "\u{a0}a.rs:1\u{a0}\u{2014} ok";
        assert_eq!(at(odd), vec![("a.rs".into(), 1, 1)]);
        assert_eq!(note_of(odd, &spots(odd)), Value::from("ok"));
        // Not places: a time, a URL, a ratio, a word with a colon.
        assert!(at("at 10:30 today").is_empty());
        assert!(at("https://x.dev/a.rs:12").is_empty());
        assert!(at("note: this is fine").is_empty());
        assert!(at("a.rs:0").is_empty());
        // The ways compilers, stack traces and editors write them.
        assert_eq!(at("app.ts:12:5 - error TS2322"), vec![("app.ts".into(), 12, 12)]);
        assert_eq!(at("app.ts(12,5): error TS2322"), vec![("app.ts".into(), 12, 12)]);
        assert_eq!(at("src/app.ts(12)"), vec![("src/app.ts".into(), 12, 12)]);
        assert_eq!(at("    at f (src/x.js:12:5)"), vec![("src/x.js".into(), 12, 12)]);
        assert_eq!(at("    at Object.<anonymous> (/abs/dir/x.js:3:7)"), vec![("/abs/dir/x.js".into(), 3, 3)]);
        // Addresses and ports aren't files.
        assert!(at("listening on localhost:8080").is_empty());
        assert!(at("http://host:3000/x and https://host:3000/app.ts:12").is_empty());
        // A Windows path isn't one of ours.
        assert!(at("C:\\x\\y.ts:12").is_empty());
        // A name with a colon in it: the first colon that leaves numbers.
        assert_eq!(at("odd:name.ts:12"), vec![("odd:name.ts".into(), 12, 12)]);
        assert_eq!(at("a:b.ts:12:5"), vec![("a:b.ts".into(), 12, 12)]);
        // The notes after a place stay out of it.
        assert_eq!(at("app.ts:12: the x is unused (twice)"), vec![("app.ts".into(), 12, 12)]);
    }

    #[test]
    fn a_name_with_spaces_offers_the_words_before_it_longest_first() {
        let names = |line: &str| spots(line).into_iter().map(|s| s.names.into_iter().map(|(n, _)| n).collect::<Vec<_>>()).collect::<Vec<_>>();
        assert_eq!(names("see my file.ts:12 there"), vec![vec!["see my file.ts", "my file.ts", "file.ts"]]);
        // Three words at most, each one space away, and not across a colon.
        assert_eq!(names("a b c d e.ts:1"), vec![vec!["b c d e.ts", "c d e.ts", "d e.ts", "e.ts"]]);
        assert_eq!(names("note: file.ts:1"), vec![vec!["file.ts"]]);
        assert_eq!(names("two  spaces.ts:1"), vec![vec!["spaces.ts"]]);
        assert_eq!(names("`my file.ts:3` here"), vec![vec!["my file.ts", "file.ts"]]);
        assert_eq!(names("in my file.ts(3,1) too"), vec![vec!["in my file.ts", "my file.ts", "file.ts"]]);
        // Where each name starts, for the note.
        let s = spots("x my file.ts:1 y");
        assert_eq!(s[0].names.iter().map(|(_, at)| *at).collect::<Vec<_>>(), vec![0, 2, 5]);
        assert_eq!(s[0].end, 14);
    }

    #[test]
    fn a_places_note_is_the_rest_of_its_line() {
        // (With the shortest name taken, as the note is when that's the file.)
        let note = |line: &str| {
            let found: Vec<Spot> = spots(line).into_iter().map(|s| Spot { names: vec![s.names.last().unwrap().clone()], ..s }).collect();
            note_of(line, &found)
        };
        assert_eq!(note("- `src/parse.rs:10` \u{2014} off by one"), Value::from("off by one"));
        assert_eq!(note("src/lib.rs:44-50: missing check"), Value::from("missing check"));
        assert_eq!(note("src/lib.rs:44"), Value::Null);
        assert_eq!(note("app.ts(12,5): error TS2322: x is unused"), Value::from("error TS2322: x is unused"));
        assert_eq!(note("    at f (src/x.js:12:5)"), Value::from("at f"));
    }

    #[test]
    fn a_note_keeps_a_bracket_at_its_end_that_closes_one_it_opened() {
        let note = |line: &str| {
            let found: Vec<Spot> = spots(line).into_iter().map(|s| Spot { names: vec![s.names.last().unwrap().clone()], ..s }).collect();
            note_of(line, &found)
        };
        // A stack frame's name, a remark in brackets, a call, a type: the
        // bracket that closes them is the note's own.
        assert_eq!(note("    at Object.<anonymous> (src/app.js:20:5)"), Value::from("at Object.<anonymous>"));
        assert_eq!(note("    at new Foo (src/app.js:20:5)"), Value::from("at new Foo"));
        assert_eq!(note("app.ts:12: the x is unused (twice)"), Value::from("the x is unused (twice)"));
        assert_eq!(note("app.ts:12 see [the docs]"), Value::from("see [the docs]"));
        assert_eq!(note("app.ts:12 calls f(g(x))"), Value::from("calls f(g(x))"));
        assert_eq!(note("app.ts:12 returns Map<K, V> \u{2014}"), Value::from("returns Map<K, V>"));
        assert_eq!(note("app.ts:12 a (b (c)"), Value::from("a (b (c)"));
        assert_eq!(note("app.ts:12 see <b>x</b>"), Value::from("see <b>x</b>"));
        assert_eq!(note("    at f (x) (src/x.js:12:5)"), Value::from("at f (x)"));
        // The brackets left around a place, a pair with nothing in it, one
        // with junk alone, one that opens nothing, and a note wrapped whole
        // are trimmed as before.
        assert_eq!(note("    at f (src/x.js:12:5)"), Value::from("at f"));
        assert_eq!(note("(see) app.ts:12"), Value::from("see"));
        assert_eq!(note("(app.ts:12 is wrong)"), Value::from("is wrong"));
        assert_eq!(note("<app.ts:12>"), Value::Null);
        assert_eq!(note("[app.ts:12] ()"), Value::Null);
        assert_eq!(note("app.ts:12 x (-)"), Value::from("x"));
        assert_eq!(note("app.ts:12 x)"), Value::from("x"));
        assert_eq!(note("app.ts:12 a > b >"), Value::from("a > b"));
        assert_eq!(note("app.ts:12 ends ("), Value::from("ends"));
        assert_eq!(note("app.ts:12 a <- b"), Value::from("a <- b"));
        // Each kind of bracket pairs on its own: a ] closes no (.
        assert_eq!(note("app.ts:12 x (a] b)"), Value::from("x (a] b)"));
        assert_eq!(note("app.ts:12 x [a) b]"), Value::from("x [a) b]"));
        // One pass, however long the line.
        let deep = format!("app.ts:12 f{}x{}", "(".repeat(100_000), ")".repeat(100_000));
        assert_eq!(note(&deep), Value::from(&deep["app.ts:12 ".len()..]));
        let stray = format!("app.ts:12 x{}", ")".repeat(200_000));
        assert_eq!(note(&stray), Value::from("x"));
    }

    #[test]
    fn reads_the_frames_of_a_python_traceback() {
        let at = |line: &str| {
            spots(line).into_iter().map(|s| (s.names.into_iter().map(|(n, _)| n).collect::<Vec<_>>(), s.first, s.last)).collect::<Vec<_>>()
        };
        let one = |name: &str, n: u32| vec![(vec![name.to_string()], n, n)];
        assert_eq!(at("  File \"/x/app.py\", line 2, in f"), one("/x/app.py", 2));
        assert_eq!(at("  File \"app.py\", line 1"), one("app.py", 1), "a syntax error's frame");
        assert_eq!(at("  File \"app.py\", line 3, in <module>"), one("app.py", 3));
        // The quotes say where the name ends: spaces in it, no words
        // before it, a quote in it (up to `", line `), no dot needed.
        assert_eq!(at("  File \"my app.py\", line 4, in g"), one("my app.py", 4));
        assert_eq!(at("File \"a\"b.py\", line 7, in f"), one("a\"b.py", 7));
        assert_eq!(at("  File \"bin/tool\", line 8"), one("bin/tool", 8));
        assert_eq!(at("  File \"Makefile\", line 9"), one("Makefile", 9));
        // An exception group's frames, one in backticks, one after a log's
        // words, and a place beside one.
        assert_eq!(at("  |   File \"pkg/mod.py\", line 5, in h"), one("pkg/mod.py", 5));
        assert_eq!(at("`File \"app.py\", line 6, in f`"), one("app.py", 6));
        assert_eq!(at("ERROR: File \"app.py\", line 6, in f"), one("app.py", 6));
        assert_eq!(at("a.rs:1 and File \"app.py\", line 2."), vec![(vec!["a.rs".to_string()], 1, 1), (vec!["app.py".to_string()], 2, 2)]);
        // A frame is read whole: what looks like a place inside its name is
        // the name's, and the next frame on the line is its own.
        assert_eq!(at("  File \"a.py:3\", line 2, in f"), one("a.py:3", 2));
        assert_eq!(at("File \"a.py\", line 1, File \"b.py\", line 2"), vec![(vec!["a.py".to_string()], 1, 1), (vec!["b.py".to_string()], 2, 2)]);
        // Not Python's frames.
        for line in [
            "  File app.py, line 2",
            "  File \"app.py\" line 2",
            "  file \"app.py\", line 2",
            "  Files \"app.py\", line 2",
            "  TheFile \"app.py\", line 2",
            "  File  \"app.py\", line 2",
            "  File\"app.py\", line 2",
            "  File \"app.py\", line 2x",
            "  File \"app.py\", line 0",
            "  File \"app.py\", line",
            "  File \"app.py\", line x",
            "  File \"app.py\", line 99999999999",
            "  File \"\", line 2",
            "  File \"C:\\x\\app.py\", line 2",
        ] {
            assert!(at(line).is_empty(), "{line}: {:?}", at(line));
        }
        // The note is the rest: the function, or nothing.
        let note = |line: &str| note_of(line, &spots(line));
        assert_eq!(note("  File \"/x/app.py\", line 2, in f"), Value::from("in f"));
        assert_eq!(note("  File \"app.py\", line 1"), Value::Null);
        assert_eq!(note("  File \"app.py\", line 3, in <module>"), Value::from("in <module>"));
        assert_eq!(note("  |   File \"pkg/mod.py\", line 5, in h"), Value::from("in h"));
        assert_eq!(note("`File \"app.py\", line 6, in <lambda>`"), Value::from("in <lambda>"));
        assert_eq!(note("  File \"my app.py\", line 4, in g"), Value::from("in g"));
        // Where each frame starts and ends, for the note.
        let s = spots("  File \"app.py\", line 12, in f");
        assert_eq!((s[0].start(), s[0].end), (2, 24));
    }
}

// ---------------------------------------------------------------- reviewed is staged

/// The repository FLAGS' --root is in, or why it has to be one.
fn repo_of(f: &Flags, why: &str) -> Result<(Repo, PathBuf)> {
    let dir = run::folder(&f.root()?)?;
    let repo = scan::repo_at(&dir)?.ok_or_else(|| {
        Error::new(Code::NotARepo, format!("{} isn't in a git repository", dir.display())).help(why.to_string())
    })?;
    Ok((repo, dir))
}

/// The repository FLAGS' --root is in and what its source lists, or why it
/// has to be in one.
fn look_of(f: &Flags, why: &str) -> Result<Look> {
    let dir = run::folder(&f.root()?)?;
    scan::look(&dir, &f.source)?.ok_or_else(|| {
        Error::new(Code::NotARepo, format!("{} isn't in a git repository", dir.display())).help(why.to_string())
    })
}

/// The files each --path names, as the source lists them.
fn picked_files(f: &Flags, look: &Look) -> Result<Vec<File>> {
    if f.paths.is_empty() {
        return Err(Error::new(Code::BadArgs, "--path says which file").help("one --path per file; --lines with one of them"));
    }
    let mut out: Vec<File> = Vec::new();
    // todo shows no rename (it's the index against the files), but a
    // renamed file is staged and unstaged by both its names, as in diff:
    // the status the listing came from still says which.
    let mut renames: Option<Vec<File>> = None;
    for p in &f.paths {
        inside(p)?;
        let mut file = changed_file(look, &f.source, p)?;
        if matches!(f.source, Source::Todo) && file.old_path.is_none() {
            if renames.is_none() {
                renames = Some(scan::status_files(&look.status));
            }
            file.old_path = renames.iter().flatten().find(|x| x.path == file.path).and_then(|x| x.old_path.clone());
        }
        if !out.iter().any(|x| x.path == file.path) {
            out.push(file);
        }
    }
    let picks = f.lines.as_deref().map(review::picks).transpose()?;
    if picks.is_some() && out.len() != 1 {
        return Err(Error::new(Code::BadArgs, "--lines is for one file at a time").help("one --path with it"));
    }
    Ok(out)
}

/// Reviewed: the files (or some lines of one, --lines) staged, or with
/// --unstage the review taken back. What it replaced is kept, for `rift undo`.
fn do_stage(f: &Flags) -> Result<Value> {
    let look = look_of(f, "reviewed is staged, so the folder has to be in a repository")?;
    let files = picked_files(f, &look)?;
    let picks = f.lines.as_deref().map(review::picks).transpose()?;
    let (repo, dir) = (&look.repo, &look.dir);
    let done = review::stage(repo, &files, picks.as_deref(), &f.source, f.unstage)?;
    Ok(json!({
        "rift": 1,
        "kind": if f.unstage { "unstaged" } else { "staged" },
        "root": dir.display().to_string(),
        "files": done.files,
        "undo": done.undo.map(|u| u.display().to_string()),
        "error": Value::Null,
    }))
}

/// What isn't reviewed yet, thrown away: the files' unstaged changes (a file
/// nobody added goes), or some lines of one. Staged lines stay.
fn do_discard(f: &Flags) -> Result<Value> {
    let look = look_of(f, "Rift throws away what git can bring back, so the folder has to be in a repository")?;
    let files = picked_files(f, &look)?;
    let picks = f.lines.as_deref().map(review::picks).transpose()?;
    let (repo, dir) = (&look.repo, &look.dir);
    let done = review::discard(repo, &files, picks.as_deref(), &f.source)?;
    Ok(json!({
        "rift": 1,
        "kind": "discarded",
        "root": dir.display().to_string(),
        "files": done.files,
        "undo": done.undo.map(|u| u.display().to_string()),
        "error": Value::Null,
    }))
}

/// What a stage, an unstage or a throw-away did, put back; `redo` is what
/// the undo itself replaced, for `rift undo` to do it again.
fn do_undo(f: &Flags) -> Result<Value> {
    let (repo, dir) = repo_of(f, "an undo is for a repository's files and index")?;
    let path = f.undo.clone().ok_or_else(|| Error::new(Code::BadArgs, "--undo names the undo to put back")
        .help("what rift stage or rift discard answered with"))?;
    let done = review::undo(&repo, Path::new(&path))?;
    Ok(json!({
        "rift": 1,
        "kind": "undone",
        "root": dir.display().to_string(),
        "files": done.files,
        // What the undo replaced, kept the same way: an undo of it does the
        // thing again.
        "redo": done.redo.display().to_string(),
        "error": Value::Null,
    }))
}

// ---------------------------------------------------------------- grep

/// Places found at most, so a search for "e" can't fill the window.
const MAX_FOUND: usize = 1000;

/// The lines the changes add (what the source compares) that have --find's
/// text: as places the panel opens, each with its line as the note. Smart
/// case, as ripgrep's: a capital letter in the text makes it match case.
/// With --all, every line the diffs show counts (removed and unchanged ones
/// too), and each place says which side it is on.
fn do_grep(f: &Flags) -> Result<Value> {
    let text = f.find.clone().filter(|t| !t.is_empty()).ok_or_else(|| {
        Error::new(Code::BadArgs, "--find is the text to look for").help("in the lines the changes add: --find TODO")
    })?;
    if f.roots.is_empty() {
        return Err(Error::new(Code::BadArgs, "--root says which folder to look in"));
    }
    let exact = text.chars().any(char::is_uppercase);
    let want = if exact { text.clone() } else { text.to_lowercase() };
    let has = |line: &str| if exact { line.contains(&want) } else { line.to_lowercase().contains(&want) };
    // What each folder's diff has, every folder at once; then in order, so
    // the thousandth place is the same one whatever finished first.
    let looked = run::each(f.roots.iter().map(|given| move || grep_root(given, f, &has)).collect());
    let mut places = Vec::new();
    let mut more = false;
    'roots: for root in looked {
        let Some((dir, top, found)) = root? else { continue };
        for (file, n, side, line) in found {
            if places.len() >= MAX_FOUND {
                more = true;
                break 'roots;
            }
            let mut place = json!({
                "root": dir.display().to_string(),
                "top": top.display().to_string(),
                "file": file,
                "lines": [n, n],
                "note": line.trim().chars().take(200).collect::<String>(),
            });
            if f.all {
                place["side"] = Value::from(side.to_string());
            }
            places.push(place);
        }
    }
    Ok(json!({
        "rift": 1,
        "kind": "places",
        "what": format!("\u{201c}{text}\u{201d}"),
        "places": places,
        "more": more,
        "error": Value::Null,
    }))
}

/// The diff grep reads SOURCE's lines from, against BASE, with CONTEXT (-UN):
/// as `rift diff` reads one, nearby changes as hunks of their own, and the
/// two that compare the index (todo, staged) reading a file added with
/// `git add -N` as not in it (`scan::ITA`).
fn grep_args(source: &Source, base: &str, context: &str) -> Vec<String> {
    let mut args: Vec<String> = match source {
        Source::Diff => vec!["diff".into(), base.to_string(), "-M".into()],
        Source::Todo => vec!["diff".into(), scan::ITA.into()],
        Source::Staged => vec!["diff".into(), "--cached".into(), scan::ITA.into(), base.to_string(), "-M".into()],
        Source::Show(rev) => vec!["show".into(), "--format=".into(), scan::FIRST_PARENT.into(), "-M".into(), rev.clone()],
    };
    for a in ["--no-color", "--no-ext-diff", "--no-textconv", context, "--inter-hunk-context=0", "--src-prefix=a/", "--dst-prefix=b/"] {
        args.push(a.into());
    }
    args
}

/// One folder's finds: the added lines of its diff (and of its files nobody
/// added yet) that HAS says yes to, as (path, line, side, text), sorted by
/// path and line; with --all, the removed and unchanged lines too (a removed
/// line by its old number). None for a folder that isn't in a repository.
#[allow(clippy::type_complexity)]
fn grep_root(given: &str, f: &Flags, has: &dyn Fn(&str) -> bool) -> Result<Option<(PathBuf, PathBuf, Vec<(String, u32, char, String)>)>> {
    let source = &f.source;
    let dir = run::folder(given)?;
    let context = if f.all { format!("-U{}", f.context) } else { "-U0".to_string() };
    let more = |base: &str| -> Vec<Vec<String>> { vec![grep_args(source, base, &context)] };
    let Some((repo, status, outs)) = scan::look_bare(&dir, &more)? else { return Ok(None) };
    let out = outs.into_iter().next().expect("the diff answers")?;
    // A commit that isn't there is said as scan says it, not as git does.
    if let (Source::Show(rev), false) = (source, out.ok()) {
        scan::commit_check(&repo, rev)?;
    }
    let out = need(out, "git diff", &repo.top)?;
    let mut found: Vec<(String, u32, char, String)> = Vec::new();
    for (path, sides) in review::read(&out.out) {
        for h in &sides.hunks {
            for l in h.lines.iter().filter(|l| f.all || l.kind == b'+') {
                let line = String::from_utf8_lossy(&l.text);
                if has(&line) {
                    let n = if l.kind == b'-' { l.old } else { l.new };
                    found.push((path.clone(), n.unwrap_or(0), l.kind as char, line.into_owned()));
                }
            }
        }
    }
    // A file nobody added yet: every line of it is added.
    if matches!(source, Source::Diff | Source::Todo) {
        for file in scan::status_files(&status).iter().filter(|x| x.untracked) {
            let Ok(bytes) = std::fs::read(repo.top.join(&file.path)) else { continue };
            if bytes.len() > 4 << 20 || bytes.contains(&0) {
                continue;
            }
            for (i, line) in String::from_utf8_lossy(&bytes).split('\n').enumerate() {
                if has(line) {
                    found.push((file.path.clone(), i as u32 + 1, '+', line.to_string()));
                }
            }
        }
    }
    // By path and line, a removed line before the added one that took its
    // place, as a diff has them.
    let rank = |side: char| match side {
        '-' => 0,
        '+' => 1,
        _ => 2,
    };
    found.sort_by(|a, b| (&a.0, a.1, rank(a.2), &a.3).cmp(&(&b.0, b.1, rank(b.2), &b.3)));
    Ok(Some((dir, repo.top.clone(), found)))
}
