//! What changed, and in which files.
//!
//! Four sources, the panel's four views: everything not committed yet
//! (`diff`: the last commit against the files, the way `git diff HEAD` and
//! `hunk diff` show it), what's left to review (`todo`: the index against the
//! files, `git diff`, since reviewed is staged), what's reviewed (`staged`:
//! the last commit against the index, `git diff --cached`), and one commit's
//! own change (`show`, the way `git show` and `hunk show` do). All of it
//! comes straight out of git.
//!
//! Every git command that doesn't need another's answer runs side by side
//! (`look`): where the top is, what the status says and the diffs the counts
//! come from all start at once, so a scan costs about one git call, not six.
use crate::err::{Code, Error, Result};
use crate::run::{git, need, Batch, Out};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Repo {
    pub name: String,
    pub top: PathBuf,
    /// The branch, or None when the head is detached.
    pub branch: Option<String>,
    /// No commit yet, so there is nothing to compare against.
    pub initial: bool,
    pub upstream: bool,
    pub ahead: u32,
    pub behind: u32,
    pub head: Option<String>,
    /// What "since the last commit" compares against: HEAD, or the empty
    /// tree in a repository that has no commit yet.
    pub base: String,
}

#[derive(Debug, Clone)]
pub struct File {
    pub path: String,
    pub old_path: Option<String>,
    /// A for added, M for changed, D for deleted, R for renamed, U for a
    /// conflict.
    pub status: char,
    pub add: u32,
    pub del: u32,
    pub binary: bool,
    /// Not in the repository yet, so all of it is new.
    pub untracked: bool,
    pub conflict: bool,
    /// Some of its change is staged (in the index): reviewed.
    pub staged: bool,
    /// Some of its change isn't staged yet: left to review.
    pub todo: bool,
    /// (diff and todo) the lines changed since the last commit, and how many
    /// of those are reviewed; None for a binary file or a commit.
    pub changed: Option<u32>,
    pub reviewed: Option<u32>,
    /// The index's object id for the file, as `git status --porcelain=v2`
    /// gives it (its hI: all zeros for a file staged as deleted), so a panel
    /// can tell whose staged content changed without reading every diff
    /// again; None for an untracked file (the index has no entry), for a file
    /// in a merge conflict (the index has its stages instead of one entry)
    /// and in a commit's own change.
    pub index: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Commit {
    pub id: String,
    pub short: String,
    pub subject: String,
    pub author: String,
    pub when: String,
    /// Its first parent; None for a repository's first commit.
    pub parent: Option<String>,
    /// How many parents it has: none for a repository's first commit, one
    /// for most, two or more for a merge (whose change is read against its
    /// first parent: `FIRST_PARENT`).
    pub parents: usize,
}

/// How a commit's change is read: against its first parent. A commit that
/// isn't a merge has only that one, so nothing changes for it; a merge would
/// otherwise come as git's combined diff (`diff --cc`, `@@@` hunks, only the
/// lines that differ from every parent, and only the files that do), which
/// isn't one change to review. Against its first parent a merge shows what it
/// brought into its branch, as review tools show one. git show has read
/// `--first-parent` this way for a long time (since 2.31 it means
/// `--diff-merges=first-parent`, which older gits don't know), and no
/// `log.diffMerges` setting changes it (`-m` would follow that setting).
pub const FIRST_PARENT: &str = "--first-parent";

/// Which change Rift is looking at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Everything not committed yet, staged (reviewed) or not.
    Diff,
    /// What's left to review: the index against the files.
    Todo,
    /// What's reviewed: the last commit against the index.
    Staged,
    /// One commit's own change.
    Show(String),
}

impl Source {
    pub fn name(&self) -> &'static str {
        match self {
            Source::Diff => "diff",
            Source::Todo => "todo",
            Source::Staged => "staged",
            Source::Show(_) => "show",
        }
    }
    pub fn rev(&self) -> Option<&str> {
        match self {
            Source::Show(r) => Some(r),
            _ => None,
        }
    }
}

/// `git rev-parse` for the top and the common dir in one go: each option
/// prints its own line, and a folder that isn't in a repository fails on the
/// first exactly as it would alone. The common dir comes twice, as git
/// writes it and absolute (`--path-format`, git 2.31): an older git prints
/// that option back instead, and then `where_of` makes the first one
/// absolute itself, as git would.
const WHERE: &[&str] = &["rev-parse", "--show-toplevel", "--git-common-dir", "--path-format=absolute", "--git-common-dir"];
/// What an older git prints back for the option it doesn't know.
const NO_FORMAT: &str = "--path-format=absolute";
/// One `git status` for the head's line and the files: `--branch` adds the
/// `# ` fields in front, `-uall` lists the files in a new folder, not just
/// the folder.
const STATUS: &[&str] = &["status", "--porcelain=v2", "--branch", "-z", "-uall"];

/// How a file added with `git add -N` (intent to add) reads in a diff that
/// compares the index: not in it yet (so not staged), and new against it.
/// git 2.19 made that the default; 2.11 to 2.18 need asking, or they show
/// the file staged as an empty one and changed from empty since. Never on a
/// diff from the last commit to the files (`git diff HEAD`), where those
/// gits would leave the file out altogether.
pub const ITA: &str = "--ita-invisible-in-index";

/// The repository's top and its common dir from WHERE's answer; None when
/// the folder isn't in a repository, which isn't an error: changes get into
/// such a folder through Rift, and the panel says so. It is the first thing
/// every command reads, so this is where a git too old for Rift is refused
/// (`run::gate`), before any of its answers about a repository is used: one
/// that knows `--path-format` (2.31) is new enough without being asked, and
/// a folder that isn't in a repository has nothing of git's to use.
fn where_of(out: Result<Out>, dir: &Path) -> Result<Option<(PathBuf, String)>> {
    let out = out?;
    if !out.ok() {
        // "not a git repository", or on a folder of its own filesystem
        // (Linux's /tmp is one) "not a git repository (or any parent up to
        // mount point /tmp)" with "Stopping at filesystem boundary" under it,
        // or a .git file that names a git folder that isn't one (a worktree
        // whose repository was deleted: git 2.56 and newer say "gitfile does
        // not point to a valid repository", older gits "not a git repository:
        // <that git folder>"): either way, no repository, which isn't an
        // error (and nothing of git's to use).
        let all = out.err.to_lowercase();
        if all.contains("not a git repository")
            || all.contains("stopping at filesystem boundary")
            || all.contains("gitfile does not point to a valid repository")
        {
            return Ok(None);
        }
        // Anything else may be a git too old to know an option (before 2.15,
        // --no-optional-locks).
        crate::run::gate()?;
        let why = out.why();
        return Err(Error::new(Code::GitFailed, format!("git rev-parse: {why}")).at(dir.display().to_string()));
    }
    let text = out.text();
    // Each line as git wrote it, up to its newline and no further: a
    // folder's name can end in a space (or a tab, or a CR), which trimming
    // would take off and leave a folder that isn't there.
    let lines: Vec<&str> = text.split_terminator('\n').collect();
    let (top, common) = match lines.iter().position(|l| *l == NO_FORMAT) {
        // The top, the common dir as git writes it, and absolute: a git 2.31
        // or newer.
        None => {
            crate::run::new_enough();
            (lines.first().copied(), lines.get(2).map(|c| c.to_string()))
        }
        // A git before 2.31 (if it's new enough for Rift at all): the common
        // dir is the line before the option, relative to DIR (where git ran)
        // unless it's absolute. And before 2.25 --show-toplevel prints
        // nothing where there is no work tree (a .git folder, a bare
        // repository) instead of failing.
        Some(at) => {
            crate::run::gate()?;
            ((at == 2).then(|| lines[0]), at.checked_sub(1).map(|i| real_path(&dir.join(lines[i])).display().to_string()))
        }
    };
    let Some(top) = top else {
        // As git 2.25 and newer say it.
        return Err(Error::new(Code::GitFailed, "git rev-parse: fatal: this operation must be run in a work tree")
            .at(dir.display().to_string()));
    };
    Ok(Some((PathBuf::from(top), common.unwrap_or_default())))
}

/// PATH (absolute) as git's own real path writes it, which is what
/// `--path-format=absolute` prints: each symbolic link on the way followed,
/// `..` taking off the part before it, every other part as it is spelled
/// (macOS's own realpath would spell a name as the disk does), and a part
/// that isn't there kept as it is.
fn real_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let parts = |p: &Path| -> Vec<std::ffi::OsString> {
        p.components()
            .filter_map(|c| match c {
                Component::Normal(n) => Some(n.to_os_string()),
                Component::ParentDir => Some("..".into()),
                _ => None,
            })
            .collect()
    };
    let mut todo: std::collections::VecDeque<std::ffi::OsString> = parts(path).into();
    let mut done = PathBuf::from("/");
    // git gives up after 32 links (MAXSYMLINKS), as a loop would never end.
    let mut links = 0;
    while let Some(part) = todo.pop_front() {
        if part == ".." {
            done.pop();
            continue;
        }
        let next = done.join(&part);
        match std::fs::read_link(&next) {
            Ok(to) if links < 32 => {
                links += 1;
                if to.is_absolute() {
                    done = PathBuf::from("/");
                }
                for p in parts(&to).into_iter().rev() {
                    todo.push_front(p);
                }
            }
            _ => done = next,
        }
    }
    done
}

fn repo_from(top: PathBuf, common: &str, status: &str) -> Repo {
    let base = common.strip_suffix("/.git").unwrap_or(common);
    let name = Path::new(base)
        .file_name()
        .map(|n| n.to_string_lossy().trim_end_matches(".git").to_string())
        .unwrap_or_else(|| "repo".to_string());
    let mut repo = Repo {
        name,
        top,
        branch: None,
        initial: false,
        upstream: false,
        ahead: 0,
        behind: 0,
        head: None,
        base: "HEAD".to_string(),
    };
    for field in status.split('\0') {
        head_line(field, &mut repo);
    }
    repo
}

/// The repository a folder is in, or None when it isn't in one.
pub fn repo_at(dir: &Path) -> Result<Option<Repo>> {
    let mut b = Batch::new();
    b.add(dir, WHERE);
    b.add(dir, STATUS);
    let mut outs = b.run().into_iter();
    let Some((top, common)) = where_of(outs.next().unwrap(), dir)? else { return Ok(None) };
    let status = need(outs.next().unwrap()?, "git status", dir)?;
    let mut repo = repo_from(top, &common, &status.text());
    if repo.initial {
        repo.base = empty_tree(dir)?;
    }
    Ok(Some(repo))
}

/// The top of the repository a folder is in (None outside one), from one
/// `git rev-parse`: for the commands that only need to know where paths
/// are from.
pub fn top_of(dir: &Path) -> Result<Option<PathBuf>> {
    Ok(where_of(git(dir, WHERE), dir)?.map(|(top, _)| top))
}

/// With no commit there is no HEAD to compare with, so everything is
/// compared with the empty tree: then staged and unstaged changes both
/// show, which is what "since the last commit" means in a new repository.
fn empty_tree(dir: &Path) -> Result<String> {
    let empty = need(git(dir, &["hash-object", "-t", "tree", "/dev/null"])?, "git hash-object", dir)?;
    Ok(empty.text().trim().to_string())
}

fn head_line(field: &str, repo: &mut Repo) {
    if let Some(oid) = field.strip_prefix("# branch.oid ") {
        if oid == "(initial)" {
            repo.initial = true;
        } else {
            repo.head = Some(oid.to_string());
        }
    } else if let Some(name) = field.strip_prefix("# branch.head ") {
        repo.branch = if name == "(detached)" { None } else { Some(name.to_string()) };
    } else if field.starts_with("# branch.upstream ") {
        repo.upstream = true;
    } else if let Some(ab) = field.strip_prefix("# branch.ab ") {
        let mut parts = ab.split(' ');
        repo.ahead = parts.next().and_then(|a| a.trim_start_matches('+').parse().ok()).unwrap_or(0);
        repo.behind = parts
            .next()
            .and_then(|b| b.trim_start_matches('-').parse::<i64>().ok())
            .map(|n| n.unsigned_abs() as u32)
            .unwrap_or(0);
    }
}

// ---------------------------------------------------------------- one look

/// What one look at a folder learned: the repository it is in, the files
/// SOURCE lists (as `rift scan` lists them) and, for a commit, the commit.
pub struct Look {
    pub dir: PathBuf,
    pub repo: Repo,
    pub files: Vec<File>,
    pub commit: Option<Commit>,
    /// The `git status` the files came from, for anything else that reads
    /// it (the index entries a stage compares).
    pub status: String,
}

/// More reads for `look` to run side by side with its own, from the
/// repository's top against its base (`HEAD`, or the empty tree): a diff's
/// own text, the versions it colours. `look` starts them at once, from the
/// folder itself and against HEAD, which is the same command whenever the
/// folder is the top and the repository has a commit; when it isn't, it runs
/// them again from the top against the right base. So an answer is only
/// ever git's answer to exactly the command the caller meant.
pub type More<'a> = dyn Fn(&str) -> Vec<Vec<String>> + 'a;

fn none(_: &str) -> Vec<Vec<String>> {
    Vec::new()
}

/// Reads the folder's repository and what SOURCE lists; None when the folder
/// isn't in a repository.
pub fn look(dir: &Path, source: &Source) -> Result<Option<Look>> {
    look_with(dir, source, &none).map(|o| o.map(|(l, _)| l))
}

/// `look`, with MORE's reads run alongside; their answers come back in
/// MORE's order.
pub fn look_with(dir: &Path, source: &Source, more: &More) -> Result<Option<(Look, Vec<Result<Out>>)>> {
    let Some((repo, status, outs, listing)) = look_core(dir, Some(source), more)? else { return Ok(None) };
    let (files, commit) = listing_of(source, &repo, &status, listing)?;
    Ok(Some((Look { dir: dir.to_path_buf(), repo, files, commit, status }, outs)))
}

/// The repository alone (no file list), its status's text, and MORE's
/// answers: for a read that wants the repository and one diff of its own.
#[allow(clippy::type_complexity)]
pub fn look_bare(dir: &Path, more: &More) -> Result<Option<(Repo, String, Vec<Result<Out>>)>> {
    Ok(look_core(dir, None, more)?.map(|(repo, status, outs, _)| (repo, status, outs)))
}

/// Where the repository is, what its status says, the reads SOURCE's listing
/// needs and MORE's, all started at once.
#[allow(clippy::type_complexity)]
fn look_core(dir: &Path, source: Option<&Source>, more: &More) -> Result<Option<(Repo, String, Vec<Result<Out>>, Vec<Result<Out>>)>> {
    let mut b = Batch::new();
    let at_where = b.add(dir, WHERE);
    let at_status = b.add(dir, STATUS);
    let listing = source.map(|s| listing_jobs(s, "HEAD")).unwrap_or_default();
    let at_list: Vec<usize> = listing.iter().map(|args| b.add(dir, args)).collect();
    let extra = more("HEAD");
    let at_more: Vec<usize> = extra.iter().map(|args| b.add(dir, args)).collect();
    let mut outs: Vec<Option<Result<Out>>> = b.run().into_iter().map(Some).collect();
    let mut take = |i: usize| outs[i].take().expect("each answer is taken once");
    // Where the repository is, and what its status says, in the order the
    // reads would fail on their own.
    let Some((top, common)) = where_of(take(at_where), dir)? else { return Ok(None) };
    let status = need(take(at_status)?, "git status", dir)?.text();
    let mut repo = repo_from(top, &common, &status);
    if repo.initial {
        repo.base = empty_tree(dir)?;
    }
    // The guess was right when the folder is the top (a pathspec and a
    // `diff.relative` setting read from where git runs) and the base is
    // HEAD; otherwise the same reads run again from the top, with the base.
    let fresh = repo.top == dir && !repo.initial;
    let (list_outs, more_outs) = if fresh {
        (at_list.iter().map(|&i| take(i)).collect::<Vec<_>>(), at_more.iter().map(|&i| take(i)).collect::<Vec<_>>())
    } else {
        let mut b = Batch::new();
        let listing = source.map(|s| listing_jobs(s, &repo.base)).unwrap_or_default();
        for args in &listing {
            b.add(&repo.top, args);
        }
        for args in &more(&repo.base) {
            b.add(&repo.top, args);
        }
        let mut outs = b.run();
        let rest = outs.split_off(listing.len());
        (outs, rest)
    };
    Ok(Some((repo, status, more_outs, list_outs)))
}

/// The reads a source's file list comes from, against BASE, in the order
/// `listing_of` wants their answers.
fn listing_jobs(source: &Source, base: &str) -> Vec<Vec<String>> {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<String>>();
    match source {
        Source::Diff => vec![
            s(&["diff", base, "-M", "--numstat", "-z"]),
            crate::review::diff_args("C", base, &[]),
            crate::review::diff_args("A", base, &[]),
            crate::review::diff_args("B", base, &[]),
        ],
        Source::Todo => vec![
            s(&["diff", ITA, "--numstat", "-z"]),
            crate::review::diff_args("C", base, &[]),
            crate::review::diff_args("A", base, &[]),
            crate::review::diff_args("B", base, &[]),
        ],
        Source::Staged => vec![
            s(&["diff", "--cached", ITA, "-M", base, "--name-status", "-z"]),
            s(&["diff", "--cached", ITA, "-M", base, "--numstat", "-z"]),
            crate::review::diff_args("A", base, &[]),
        ],
        Source::Show(rev) => vec![
            s(&["show", "-s", "--format=%H%x00%h%x00%s%x00%an%x00%aI%x00%P", rev]),
            s(&["show", "--format=", FIRST_PARENT, "--name-status", "-z", rev]),
            s(&["show", "--format=", FIRST_PARENT, "--numstat", "-z", rev]),
        ],
    }
}

/// The files a source lists, from its reads' answers (`listing_jobs`'s
/// order), checked in the order the reads would fail one after another.
fn listing_of(source: &Source, repo: &Repo, status: &str, outs: Vec<Result<Out>>) -> Result<(Vec<File>, Option<Commit>)> {
    let mut outs = outs.into_iter();
    let mut next = || outs.next().expect("every read answers");
    match source {
        Source::Diff | Source::Todo => {
            let mut files = status_files(status);
            if matches!(source, Source::Todo) {
                // Left to review is the index against the files: no rename
                // across them.
                files.retain(|f| f.todo);
                for f in &mut files {
                    f.old_path = None;
                    if f.status == 'R' {
                        f.status = 'M';
                    }
                }
            }
            counts(repo, &mut files, next()?);
            let c = need(next()?, "git diff", &repo.top)?;
            let a = need(next()?, "git diff", &repo.top)?;
            let b = need(next()?, "git diff", &repo.top)?;
            let all = crate::review::counts(&files, &c.out, &a.out, &b.out);
            for f in files.iter_mut() {
                if let Some(&(changed, reviewed)) = all.get(&f.path) {
                    f.changed = Some(changed);
                    f.reviewed = Some(reviewed);
                }
            }
            Ok((files, None))
        }
        Source::Staged => {
            // What's reviewed: the index against the last commit, each file
            // as `git diff --cached` names it, and every changed line counts
            // as reviewed. `todo` still says whether some of the file isn't.
            let names = need(next()?, "git diff", &repo.top)?;
            let mut files = name_status(&names.text());
            let mut stats = HashMap::new();
            let out = next()?;
            if out.ok() {
                numstat(&out.text(), &mut stats);
            }
            let a = need(next()?, "git diff", &repo.top)?;
            let reviewed = crate::review::read(&a.out);
            let now = status_files(status);
            for f in &mut files {
                if let Some(&(add, del, binary)) = stats.get(&f.path) {
                    f.add = add;
                    f.del = del;
                    f.binary = binary;
                }
                f.staged = true;
                if let Some(s) = now.iter().find(|s| s.path == f.path) {
                    f.todo = s.todo;
                    // A conflict's index entries aren't a review: git's to settle.
                    f.conflict = s.conflict;
                    f.staged = !s.conflict;
                    f.index = s.index.clone();
                }
                if !f.binary {
                    let n = reviewed.get(&f.path).map(|s| s.del.len() + s.add.len()).unwrap_or(0);
                    f.changed = Some(n);
                    f.reviewed = Some(n);
                }
            }
            files.sort_by(|a, b| a.path.cmp(&b.path));
            Ok((files, None))
        }
        Source::Show(rev) => {
            let commit = commit_of(repo, rev, next())?;
            let names = need(next()?, "git show", &repo.top)?;
            let mut files = name_status(&names.text());
            let mut stats = HashMap::new();
            let out = next()?;
            if out.ok() {
                numstat(&out.text(), &mut stats);
            }
            for f in &mut files {
                if let Some(&(add, del, binary)) = stats.get(&f.path) {
                    f.add = add;
                    f.del = del;
                    f.binary = binary;
                }
            }
            files.sort_by(|a, b| a.path.cmp(&b.path));
            Ok((files, Some(commit)))
        }
    }
}

/// The counts git's numstat gives each of FILES; a file nobody added yet
/// counts its own lines.
fn counts(repo: &Repo, files: &mut [File], out: Out) {
    let dir = &repo.top;
    let mut stats: HashMap<String, (u32, u32, bool)> = HashMap::new();
    if out.ok() {
        numstat(&out.text(), &mut stats);
    }
    for f in files.iter_mut() {
        if let Some(&(add, del, binary)) = stats.get(&f.path) {
            f.add = add;
            f.del = del;
            f.binary = binary;
        }
        if f.untracked {
            let (add, binary) = new_file_lines(&dir.join(&f.path));
            f.add = add;
            f.binary = binary;
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
}

/// git's own list of what isn't committed, each file once, from a
/// `--porcelain=v2 -z` status (its `# ` fields are skipped).
pub fn status_files(text: &str) -> Vec<File> {
    let fields: Vec<&str> = text.split('\0').collect();
    let mut files = Vec::new();
    let mut i = 0usize;
    while i < fields.len() {
        let field = fields[i];
        i += 1;
        if field.is_empty() || field.starts_with("# ") || field.starts_with("! ") {
            continue;
        }
        if let Some(path) = field.strip_prefix("? ") {
            files.push(File {
                path: path.to_string(),
                old_path: None,
                status: 'A',
                add: 0,
                del: 0,
                binary: false,
                untracked: true,
                conflict: false,
                staged: false,
                todo: true,
                changed: None,
                reviewed: None,
                index: None,
            });
            continue;
        }
        if let Some(rest) = field.strip_prefix("u ") {
            // "u XY sub m1 m2 m3 mW h1 h2 h3 path": the path is the tenth.
            // (Its index entry is three stages, not one: no index id.)
            let path = rest.splitn(10, ' ').nth(9).unwrap_or("").to_string();
            files.push(File {
                path,
                old_path: None,
                status: 'U',
                add: 0,
                del: 0,
                binary: false,
                untracked: false,
                conflict: true,
                staged: false,
                todo: true,
                changed: None,
                reviewed: None,
                index: None,
            });
            continue;
        }
        if let Some(rest) = field.strip_prefix("1 ") {
            // "1 XY sub mH mI mW hH hI path": hI, the index's object, is the
            // sixth after XY.
            let mut parts = rest.splitn(8, ' ');
            let xy = parts.next().unwrap_or("..");
            let index = parts.nth(5).map(str::to_string);
            let path = parts.next().unwrap_or("").to_string();
            files.push(File {
                path,
                old_path: None,
                status: letter(xy),
                add: 0,
                del: 0,
                binary: false,
                untracked: false,
                conflict: false,
                staged: !xy.starts_with('.'),
                todo: !xy.ends_with('.'),
                changed: None,
                reviewed: None,
                index,
            });
            continue;
        }
        if let Some(rest) = field.strip_prefix("2 ") {
            // A rename: "2 XY sub mH mI mW hH hI Xscore path", its old path
            // the field right after this one; hI is the new path's in the index.
            let mut parts = rest.splitn(9, ' ');
            let xy = parts.next().unwrap_or("..");
            let index = parts.nth(5).map(str::to_string);
            let path = parts.nth(1).unwrap_or("").to_string();
            let old = fields.get(i).map(|s| s.to_string());
            i += 1;
            files.push(File {
                path,
                old_path: old,
                status: if xy.contains('R') { 'R' } else { letter(xy) },
                add: 0,
                del: 0,
                binary: false,
                untracked: false,
                conflict: false,
                staged: !xy.starts_with('.'),
                todo: !xy.ends_with('.'),
                changed: None,
                reviewed: None,
                index,
            });
        }
    }
    files
}

/// The letter the panel shows, from git's two-character code: the working
/// tree's change when there is one, else the index's.
fn letter(xy: &str) -> char {
    let mut c = xy.chars();
    let (x, y) = (c.next().unwrap_or('.'), c.next().unwrap_or('.'));
    let pick = if y != '.' { y } else { x };
    match pick {
        'A' => 'A',
        'D' => 'D',
        'R' => 'R',
        'C' => 'A',
        'U' => 'U',
        _ => 'M',
    }
}

/// `git diff --numstat -z`: "added\tremoved\tpath" per field, and for a
/// rename an empty path followed by the old and new paths. A binary file has
/// "-" for both counts.
pub(crate) fn numstat(text: &str, into: &mut HashMap<String, (u32, u32, bool)>) {
    let fields: Vec<&str> = text.split('\0').collect();
    let mut i = 0usize;
    while i < fields.len() {
        let field = fields[i];
        i += 1;
        if field.is_empty() {
            continue;
        }
        let mut parts = field.split('\t');
        let add = parts.next().unwrap_or("");
        let del = parts.next().unwrap_or("");
        let mut path = parts.next().unwrap_or("").to_string();
        if path.is_empty() {
            // The rename's two paths come as their own fields.
            i += 1;
            path = fields.get(i).map(|s| s.to_string()).unwrap_or_default();
            i += 1;
        }
        if path.is_empty() {
            continue;
        }
        let binary = add == "-";
        let entry = into.entry(path).or_insert((0, 0, false));
        entry.0 += add.parse::<u32>().unwrap_or(0);
        entry.1 += del.parse::<u32>().unwrap_or(0);
        entry.2 |= binary;
    }
}

/// How many lines a file nobody has committed yet adds, and whether it's
/// binary. Big files are counted but not read whole.
fn new_file_lines(path: &Path) -> (u32, bool) {
    const MAX: u64 = 4 << 20;
    let Ok(meta) = std::fs::metadata(path) else { return (0, false) };
    if meta.len() > MAX {
        return (0, true);
    }
    let Ok(bytes) = std::fs::read(path) else { return (0, false) };
    if bytes.contains(&0) {
        return (0, true);
    }
    let lines = bytes.iter().filter(|&&b| b == b'\n').count();
    let extra = if bytes.is_empty() || bytes.ends_with(b"\n") { 0 } else { 1 };
    ((lines + extra) as u32, false)
}

/// One commit: what it says about itself, from `git show -s`'s answer.
fn commit_of(repo: &Repo, rev: &str, out: Result<Out>) -> Result<Commit> {
    let out = out?;
    if !out.ok() {
        return Err(no_commit(repo, rev));
    }
    let text = out.text();
    let mut parts = text.trim_end().split('\0');
    let mut commit = Commit {
        id: parts.next().unwrap_or("").to_string(),
        short: parts.next().unwrap_or("").to_string(),
        subject: parts.next().unwrap_or("").to_string(),
        author: parts.next().unwrap_or("").to_string(),
        when: zulu(parts.next().unwrap_or("")),
        parent: None,
        parents: 0,
    };
    // %P: the parents' ids, one space between, the first parent first.
    let parents: Vec<&str> = parts.next().unwrap_or("").split(' ').filter(|p| !p.is_empty()).collect();
    commit.parent = parents.first().map(|p| p.to_string());
    commit.parents = parents.len();
    Ok(commit)
}

/// A strict ISO 8601 time (`%aI`) as git 2.45 and newer write it: UTC as
/// "Z", where older gits write "+00:00".
fn zulu(when: &str) -> String {
    match when.strip_suffix("+00:00") {
        Some(t) => format!("{t}Z"),
        None => when.to_string(),
    }
}

/// Says, as `look` would, when REV names no commit: for a read that found
/// out from a diff's failure, and wants the same words.
pub fn commit_check(repo: &Repo, rev: &str) -> Result<()> {
    let out = git(&repo.top, &["show", "-s", "--format=%H", rev])?;
    if out.ok() {
        return Ok(());
    }
    Err(no_commit(repo, rev))
}

/// Why REV names no commit: `X~N` further back than X's line of commits
/// goes says so, and how many there are; anything else is no such commit.
fn no_commit(repo: &Repo, rev: &str) -> Error {
    let at = repo.top.display().to_string();
    if let Some((from, back)) = steps_back(rev) {
        let count = git(&repo.top, &["rev-list", "--count", "--first-parent", from]);
        if let Ok(out) = count {
            if let Some(n) = out.ok().then(|| out.text().trim().parse::<u64>().ok()).flatten() {
                if back >= n {
                    return Error::new(Code::NoCommit, "no commit that far back")
                        .help(format!("it has {n} commit{}", if n == 1 { "" } else { "s" }))
                        .at(at);
                }
            }
        }
    }
    Error::new(Code::NoCommit, format!("no such commit: {rev}"))
        .help("a commit, a branch or a tag; HEAD is the last commit")
        .at(at)
}

/// "HEAD~2" as ("HEAD", 2), "main~" as ("main", 1); None for anything else.
fn steps_back(rev: &str) -> Option<(&str, u64)> {
    let (from, back) = rev.rsplit_once('~')?;
    if from.is_empty() || from.contains(['~', '^', ':', '@']) {
        return None;
    }
    let back = if back.is_empty() { 1 } else { back.parse::<u64>().ok()? };
    Some((from, back))
}

/// `--name-status -z`: a letter (R and C with a score), then the path, or
/// the old and new paths of a rename.
pub(crate) fn name_status(text: &str) -> Vec<File> {
    let fields: Vec<&str> = text.split('\0').collect();
    let mut files = Vec::new();
    let mut i = 0usize;
    while i < fields.len() {
        let code = fields[i];
        i += 1;
        if code.is_empty() {
            continue;
        }
        let first = code.chars().next().unwrap_or('M');
        let (path, old) = if first == 'R' || first == 'C' {
            let old = fields.get(i).map(|s| s.to_string());
            let new = fields.get(i + 1).map(|s| s.to_string()).unwrap_or_default();
            i += 2;
            (new, old)
        } else {
            let p = fields.get(i).map(|s| s.to_string()).unwrap_or_default();
            i += 1;
            (p, None)
        };
        if path.is_empty() {
            continue;
        }
        files.push(File {
            path,
            old_path: old,
            status: match first {
                'A' => 'A',
                'D' => 'D',
                'R' => 'R',
                'C' => 'A',
                'U' => 'U',
                _ => 'M',
            },
            add: 0,
            del: 0,
            binary: false,
            untracked: false,
            conflict: false,
            staged: false,
            todo: false,
            changed: None,
            reviewed: None,
            index: None,
        });
    }
    files
}

// ---------------------------------------------------------------- one file's diff and versions

/// A path is a path, whatever characters it has.
pub fn literal(p: &str) -> String {
    format!(":(literal){p}")
}

/// The `git diff` (or `git show`) for one file's unified diff, against
/// BASE, with OLD too for a rename: one change across two paths, which with
/// only the new one git would call a new file. None for a file nobody
/// added yet: it isn't in the repository at all, so git has nothing to
/// compare, and its own text is the whole change (`added_whole`). CONTEXT
/// lines around each change, and hunks only as near as that makes them
/// (`--inter-hunk-context=0`, whatever `diff.interHunkContext` says).
pub fn file_diff_args(source: &Source, base: &str, path: &str, old: Option<&str>, context: u32) -> Vec<String> {
    let ctx = format!("-U{context}");
    let mut args: Vec<String> = Vec::new();
    match source {
        Source::Diff | Source::Todo | Source::Staged => {
            args.push("diff".into());
            if matches!(source, Source::Staged) {
                args.push("--cached".into());
            }
            // The two that compare the index.
            if !matches!(source, Source::Diff) {
                args.push(ITA.into());
            }
            if !matches!(source, Source::Todo) {
                args.extend([base.to_string(), "-M".into()]);
            }
            for a in [ctx.as_str(), "--inter-hunk-context=0", "--no-ext-diff", "--no-textconv", "--no-color", "--src-prefix=a/", "--dst-prefix=b/", "--"] {
                args.push(a.into());
            }
            args.push(literal(path));
            if let (Source::Diff | Source::Staged, Some(old)) = (source, old) {
                args.push(literal(old));
            }
        }
        Source::Show(rev) => {
            for a in ["show", "--format=", FIRST_PARENT, &ctx, "--inter-hunk-context=0", "-M", "--no-ext-diff", "--no-textconv", "--no-color", "--src-prefix=a/", "--dst-prefix=b/", rev, "--"] {
                args.push(a.into());
            }
            args.push(literal(path));
            if let Some(old) = old {
                args.push(literal(old));
            }
        }
    }
    args
}

/// A file with no earlier version, as git writes its diff: the headers of a
/// new file (with its mode), then every line added. An empty file is the
/// headers alone; a binary one has no text to show, so nothing.
pub fn added_whole(path: &Path, name: &str) -> String {
    let Ok(bytes) = std::fs::read(path) else { return String::new() };
    if bytes.contains(&0) {
        return String::new();
    }
    let mode = if is_executable(path) { "100755" } else { "100644" };
    // A name with a tab, a quote or a backslash in it is quoted, as git does.
    let (a, b) = (crate::patch::quoted("a/", name), crate::patch::quoted("b/", name));
    let mut out = format!("diff --git {a} {b}\nnew file mode {mode}\n");
    let text = String::from_utf8_lossy(&bytes);
    let body = text.strip_suffix('\n').unwrap_or(&text);
    if body.is_empty() && bytes.is_empty() {
        return out;
    }
    let lines: Vec<&str> = body.split('\n').collect();
    out.push_str(&format!("--- /dev/null\n+++ {b}\n@@ -0,0 +1,{} @@\n", lines.len()));
    for line in lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    if !text.ends_with('\n') {
        out.push_str("\\ No newline at end of file\n");
    }
    out
}

/// The `git show` that reads one version of a file, for the colours: what
/// SOURCE compares from (`old`) and to (`new`). None when that side isn't
/// in git (the file as it is now is read from the disk).
pub fn version_args(source: &Source, base: &str, path: &str, old_path: &str) -> (Option<Vec<String>>, Option<Vec<String>>) {
    let show = |what: String| Some(vec!["show".to_string(), what]);
    match source {
        Source::Diff => (show(format!("{base}:{old_path}")), None),
        Source::Todo => (show(format!(":{path}")), None),
        Source::Staged => (show(format!("{base}:{old_path}")), show(format!(":{path}"))),
        Source::Show(rev) => (show(format!("{rev}^:{old_path}")), show(format!("{rev}:{path}"))),
    }
}

/// Whether SOURCE has an old (new) version of FILE to colour at all. Either
/// can be missing: a file that was just added, or just deleted.
pub fn has_versions(repo: &Repo, source: &Source, file: &File) -> (bool, bool) {
    match source {
        Source::Diff => (!(repo.initial || file.untracked || file.status == 'A'), file.status != 'D'),
        Source::Todo => (!file.untracked, file.status != 'D'),
        Source::Staged => (!(repo.initial || file.status == 'A'), file.status != 'D'),
        Source::Show(_) => (file.status != 'A', file.status != 'D'),
    }
}

/// One version's text from `git show`'s answer: None when git hasn't it, or
/// it isn't text.
pub fn shown(out: Result<Out>) -> Option<String> {
    let out = out.ok()?;
    if !out.ok() {
        return None;
    }
    text_of(out.out)
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}
#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    false
}

pub fn text_of(bytes: Vec<u8>) -> Option<String> {
    if bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_letter_is_the_working_trees_change_when_there_is_one() {
        assert_eq!(letter("M."), 'M'); // staged, not changed since
        assert_eq!(letter(".M"), 'M');
        assert_eq!(letter("A."), 'A');
        assert_eq!(letter(".D"), 'D');
        assert_eq!(letter("AM"), 'M'); // added, then changed again
        assert_eq!(letter("R."), 'R');
        assert_eq!(letter("C."), 'A'); // a copy reads as a new file
        assert_eq!(letter(".."), 'M');
    }

    #[test]
    fn counts_added_and_removed_lines_per_file() {
        let mut stats = HashMap::new();
        numstat("3\t1\tsrc/a.rs\u{0}0\t7\tnotes.md\u{0}", &mut stats);
        assert_eq!(stats.get("src/a.rs"), Some(&(3, 1, false)));
        assert_eq!(stats.get("notes.md"), Some(&(0, 7, false)));
    }

    #[test]
    fn a_binary_file_has_no_counts_and_says_so() {
        let mut stats = HashMap::new();
        numstat("-\t-\tlogo.png\u{0}", &mut stats);
        assert_eq!(stats.get("logo.png"), Some(&(0, 0, true)));
    }

    #[test]
    fn a_renames_two_paths_come_as_their_own_fields() {
        let mut stats = HashMap::new();
        numstat("2\t2\t\u{0}old/a.rs\u{0}new/a.rs\u{0}1\t0\tb.txt\u{0}", &mut stats);
        assert_eq!(stats.get("new/a.rs"), Some(&(2, 2, false)));
        assert_eq!(stats.get("b.txt"), Some(&(1, 0, false)));
        assert_eq!(stats.len(), 2);
    }

    #[test]
    fn two_runs_of_counts_add_up_for_a_repository_with_no_commit() {
        let mut stats = HashMap::new();
        numstat("1\t0\ta\u{0}", &mut stats);
        numstat("2\t3\ta\u{0}", &mut stats);
        assert_eq!(stats.get("a"), Some(&(3, 3, false)));
    }

    #[test]
    fn reads_the_branch_and_what_is_to_push() {
        let mut r = Repo {
            name: "x".into(),
            top: PathBuf::from("/x"),
            branch: None,
            initial: false,
            upstream: false,
            ahead: 0,
            behind: 0,
            head: None,
            base: "HEAD".into(),
        };
        for field in [
            "# branch.oid abc123",
            "# branch.head main",
            "# branch.upstream origin/main",
            "# branch.ab +2 -1",
        ] {
            head_line(field, &mut r);
        }
        assert_eq!(r.branch.as_deref(), Some("main"));
        assert_eq!((r.ahead, r.behind, r.upstream, r.initial), (2, 1, true, false));
        assert_eq!(r.head.as_deref(), Some("abc123"));
    }

    #[test]
    fn a_repository_with_no_commit_says_so_and_a_detached_head_has_no_branch() {
        let mut r = Repo {
            name: "x".into(),
            top: PathBuf::from("/x"),
            branch: Some("old".into()),
            initial: false,
            upstream: false,
            ahead: 0,
            behind: 0,
            head: None,
            base: "HEAD".into(),
        };
        head_line("# branch.oid (initial)", &mut r);
        head_line("# branch.head (detached)", &mut r);
        assert!(r.initial && r.branch.is_none() && r.head.is_none());
    }

    #[test]
    fn the_status_files_and_the_head_lines_come_from_one_status() {
        // One `git status --branch -uall`: its `# ` fields are the head's, and
        // the rest are the files, so one read serves both.
        let text = "# branch.oid abc\u{0}# branch.head main\u{0}1 .M N... 100644 100644 100644 a b src/a.rs\u{0}\
                    2 R. N... 100644 100644 100644 a b R100 new.rs\u{0}old.rs\u{0}? fresh.txt\u{0}";
        let files = status_files(text);
        let got: Vec<(&str, char, Option<&str>, bool)> =
            files.iter().map(|f| (f.path.as_str(), f.status, f.old_path.as_deref(), f.untracked)).collect();
        assert_eq!(got, vec![("src/a.rs", 'M', None, false), ("new.rs", 'R', Some("old.rs"), false), ("fresh.txt", 'A', None, true)]);
        let mut r = repo_from(PathBuf::from("/x"), "/x/.git", text);
        assert_eq!((r.branch.take().as_deref(), r.head.as_deref(), r.name.as_str()), (Some("main"), Some("abc"), "x"));
    }

    #[test]
    fn each_file_says_its_index_object_as_the_status_gives_it() {
        // hI, the index's object, is the eighth field of a changed entry and
        // of a rename (its score and path come after it); an untracked file
        // has no index entry, a conflict three stages instead of one, and a
        // file staged as deleted git's zero id. A path with spaces keeps them.
        let (h, i, z) = ("1111111111111111111111111111111111111111", "2222222222222222222222222222222222222222", "0000000000000000000000000000000000000000");
        let text = format!(
            "# branch.oid abc\u{0}1 MM N... 100644 100644 100644 {h} {i} src/a b.rs\u{0}\
             1 .M N... 100644 100644 100644 {h} {h} same.rs\u{0}1 D. N... 100644 000000 000000 {h} {z} gone.rs\u{0}\
             2 R. N... 100644 100644 100644 {h} {i} R100 new.rs\u{0}old.rs\u{0}\
             u UU N... 100644 100644 100644 100644 {h} {i} {z} both.rs\u{0}? fresh.txt\u{0}"
        );
        let files = status_files(&text);
        let got: Vec<(&str, Option<&str>)> = files.iter().map(|f| (f.path.as_str(), f.index.as_deref())).collect();
        assert_eq!(
            got,
            vec![("src/a b.rs", Some(i)), ("same.rs", Some(h)), ("gone.rs", Some(z)), ("new.rs", Some(i)), ("both.rs", None), ("fresh.txt", None)]
        );
        assert_eq!(files[3].old_path.as_deref(), Some("old.rs"), "the rename's old path is still the next field");
        // A commit's own files (name-status) have no index entry to speak of.
        assert!(name_status("M\u{0}a.rs\u{0}R090\u{0}o.rs\u{0}n.rs\u{0}").iter().all(|f| f.index.is_none()));
    }

    #[test]
    fn the_file_diff_names_a_renames_two_paths_only_since_the_last_commit() {
        let diff = file_diff_args(&Source::Diff, "HEAD", "new.rs", Some("old.rs"), 3);
        assert_eq!(diff[..3], ["diff", "HEAD", "-M"]);
        assert_eq!(diff[diff.len() - 2..], [":(literal)new.rs", ":(literal)old.rs"]);
        let todo = file_diff_args(&Source::Todo, "HEAD", "new.rs", Some("old.rs"), 0);
        assert_eq!(todo[0], "diff");
        assert!(!todo.contains(&"HEAD".to_string()) && !todo.contains(&":(literal)old.rs".to_string()), "{todo:?}");
        assert!(todo.contains(&"-U0".to_string()));
        let show = file_diff_args(&Source::Show("abc".into()), "HEAD", "n", Some("o"), 3);
        assert_eq!(show[0], "show");
        assert_eq!(show[show.len() - 4..], ["abc", "--", ":(literal)n", ":(literal)o"]);
        // What's reviewed is the index against the last commit: --cached, and
        // a rename by both names too.
        let staged = file_diff_args(&Source::Staged, "HEAD", "n", Some("o"), 3);
        assert_eq!(staged[..5], ["diff", "--cached", ITA, "HEAD", "-M"]);
        assert_eq!(staged[staged.len() - 2..], [":(literal)n", ":(literal)o"]);
        // Hunks as near as the context makes them, whatever
        // diff.interHunkContext says.
        for args in [&diff, &todo, &show, &staged] {
            assert!(args.contains(&"--inter-hunk-context=0".to_string()), "{args:?}");
        }
    }

    #[test]
    fn a_commit_is_read_against_its_first_parent() {
        // Its files, their counts and one file's diff: a merge against its
        // first parent (git would write a combined diff), anything else as
        // it always was (it has only that parent).
        assert_eq!(FIRST_PARENT, "--first-parent");
        let show = file_diff_args(&Source::Show("abc".into()), "HEAD", "n", Some("o"), 3);
        assert!(show.contains(&FIRST_PARENT.to_string()), "{show:?}");
        let jobs = listing_jobs(&Source::Show("abc".into()), "HEAD");
        assert_eq!(jobs.len(), 3);
        for job in &jobs[1..] {
            assert!(job.contains(&FIRST_PARENT.to_string()) && job.contains(&"abc".to_string()), "{job:?}");
        }
        assert!(jobs[1].contains(&"--name-status".to_string()) && jobs[2].contains(&"--numstat".to_string()), "{jobs:?}");
        // The other sources compare no commit with its parents.
        for source in [Source::Diff, Source::Todo, Source::Staged] {
            assert!(!file_diff_args(&source, "HEAD", "n", None, 3).contains(&FIRST_PARENT.to_string()));
            assert!(listing_jobs(&source, "HEAD").iter().all(|j| !j.contains(&FIRST_PARENT.to_string())));
        }
    }

    #[test]
    fn a_commit_says_how_many_parents_it_has_and_names_the_first() {
        let repo = Repo {
            name: "x".into(),
            top: PathBuf::from("/x"),
            branch: None,
            initial: false,
            upstream: false,
            ahead: 0,
            behind: 0,
            head: None,
            base: "HEAD".into(),
        };
        let (a, b, c) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        // `git show -s --format=%H%x00%h%x00%s%x00%an%x00%aI%x00%P`, as git writes it.
        let answer = |parents: &str| -> Result<Out> {
            Ok(Out { code: 0, out: format!("{c}\u{0}ccc\u{0}a subject\u{0}Test\u{0}2026-01-02T03:04:05Z\u{0}{parents}\n").into_bytes(), err: String::new() })
        };
        let (ab, bac) = (format!("{a} {b}"), format!("{b} {a} {c}"));
        for (parents, first, n) in [("", None, 0), (a.as_str(), Some(&a), 1), (ab.as_str(), Some(&a), 2), (bac.as_str(), Some(&b), 3)] {
            let commit = commit_of(&repo, "HEAD", answer(parents)).unwrap();
            assert_eq!((commit.parent.as_ref(), commit.parents), (first, n), "{parents:?}");
            assert_eq!((commit.id.as_str(), commit.short.as_str(), commit.subject.as_str()), (c.as_str(), "ccc", "a subject"));
            assert_eq!((commit.author.as_str(), commit.when.as_str()), ("Test", "2026-01-02T03:04:05Z"));
        }
    }

    #[test]
    fn a_rev_that_steps_back_says_from_where_and_how_far() {
        assert_eq!(steps_back("HEAD~2"), Some(("HEAD", 2)));
        assert_eq!(steps_back("main~"), Some(("main", 1)));
        assert_eq!(steps_back("HEAD~0"), Some(("HEAD", 0)));
        for other in ["HEAD", "abc123", "HEAD^", "HEAD~2^", "HEAD~x", "~3", "HEAD@{1}~2", "a:b~1"] {
            assert_eq!(steps_back(other), None, "{other}");
        }
    }

    fn answer(text: &str) -> Result<Out> {
        Ok(Out { code: 0, out: text.as_bytes().to_vec(), err: String::new() })
    }

    #[test]
    fn where_a_folder_is_reads_every_gits_answer_alike() {
        let sub = Path::new("/x/repo/sub/deep");
        let want = Some((PathBuf::from("/x/repo"), "/x/repo/.git".to_string()));
        // git 2.31 and newer: the top, the common dir as git writes it, and
        // absolute.
        assert_eq!(where_of(answer("/x/repo\n../../.git\n/x/repo/.git\n"), sub).unwrap(), want);
        // Older: the option comes back as a line, and the common dir before
        // it is made absolute against the folder git ran in.
        assert_eq!(where_of(answer("/x/repo\n../../.git\n--path-format=absolute\n../../.git\n"), sub).unwrap(), want);
        assert_eq!(where_of(answer("/x/repo\n.git\n--path-format=absolute\n.git\n"), Path::new("/x/repo")).unwrap(), want);
        // A linked worktree's (or a submodule's) is absolute already.
        let wt = Some((PathBuf::from("/x/wt"), "/x/repo/.git".to_string()));
        assert_eq!(where_of(answer("/x/wt\n/x/repo/.git\n--path-format=absolute\n/x/repo/.git\n"), Path::new("/x/wt/a")).unwrap(), wt);
        // Before 2.25 a folder with no work tree (a .git folder, a bare
        // repository) has no top, and says so as git 2.25 and newer say it.
        for none in [".\n--path-format=absolute\n.\n", "..\n--path-format=absolute\n..\n"] {
            let e = where_of(answer(none), Path::new("/x/repo/.git")).unwrap_err();
            assert_eq!((e.code, e.message.as_str()), (Code::GitFailed, "git rev-parse: fatal: this operation must be run in a work tree"));
            assert_eq!(e.at.as_deref(), Some("/x/repo/.git"));
        }
        // No repository at all is no error.
        let not = Out { code: 128, out: Vec::new(), err: "fatal: not a git repository (or any of the parent directories): .git\n".into() };
        assert_eq!(where_of(Ok(not), sub).unwrap(), None);
        // Nor is a worktree whose repository was deleted (its .git file names
        // a git folder that isn't one), as each git says it: 2.56 and newer,
        // 2.17 to 2.45, and Apple's 2.54.
        for said in [
            "fatal: gitfile does not point to a valid repository: /x/wt/.git\n",
            "fatal: not a git repository: /x/repo/.git/worktrees/wt\n",
            "fatal: not a git repository: (null)\n",
        ] {
            let gone = Out { code: 128, out: Vec::new(), err: said.into() };
            assert_eq!(where_of(Ok(gone), Path::new("/x/wt")).unwrap(), None, "{said}");
        }
        // The name comes from the common dir, wherever the folder is.
        let (top, common) = where_of(answer("/x/repo\n../../.git\n--path-format=absolute\n../../.git\n"), sub).unwrap().unwrap();
        assert_eq!(repo_from(top, &common, "").name, "repo");
    }

    #[test]
    fn where_a_folder_is_keeps_each_of_gits_lines_up_to_its_newline() {
        // A folder's name may end in a space, a tab, a no-break space or a
        // CR: the top and the common dir keep it, from every git, and a git
        // dir elsewhere whose name ends so names the repository with it.
        for end in [" ", "  ", "\t", "\u{a0}", "\r", " \r"] {
            let top = format!("/x/repo{end}");
            let want = Some((PathBuf::from(&top), format!("{top}/.git")));
            let sub = PathBuf::from(format!("{top}/sub"));
            assert_eq!(where_of(answer(&format!("{top}\n../.git\n{top}/.git\n")), &sub).unwrap(), want, "{end:?}");
            assert_eq!(where_of(answer(&format!("{top}\n../.git\n{NO_FORMAT}\n../.git\n")), &sub).unwrap(), want, "{end:?}, before 2.31");
            let store = format!("/x/store{end}");
            for text in [format!("{top}\n{store}\n{store}\n"), format!("{top}\n{store}\n{NO_FORMAT}\n{store}\n")] {
                let (t, common) = where_of(answer(&text), Path::new(&top)).unwrap().unwrap();
                assert_eq!((t, repo_from(PathBuf::new(), &common, "").name), (PathBuf::from(&top), format!("store{end}")), "{end:?}");
                assert_eq!(common, store, "{end:?}");
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_path_is_made_real_as_git_makes_it() {
        let tmp = std::env::temp_dir().join(format!("rift-real-{}", crate::patch::unique()));
        std::fs::create_dir_all(tmp.join("store/real.git")).unwrap();
        std::fs::create_dir_all(tmp.join("repo/sub")).unwrap();
        let tmp = tmp.canonicalize().unwrap();
        let link = |to: &str, at: &str| std::os::unix::fs::symlink(to, tmp.join(at)).unwrap();
        // A relative link, an absolute one, and a link to a link.
        link("../store/real.git", "repo/.git");
        link(&tmp.join("store").display().to_string(), "abs");
        link("abs", "chain");
        let real = |p: &str| real_path(&tmp.join(p));
        assert_eq!(real("repo/sub/../.git"), tmp.join("store/real.git"));
        assert_eq!(real("repo/.git"), tmp.join("store/real.git"));
        assert_eq!(real("abs/real.git"), tmp.join("store/real.git"));
        assert_eq!(real("chain/real.git/../x"), tmp.join("store/x"), "a part that isn't there is kept");
        // `..` after a link takes off a part of where the link goes.
        assert_eq!(real("repo/.git/.."), tmp.join("store"));
        // Every other part as it is spelled (macOS's realpath would spell it
        // as the disk does).
        assert_eq!(real("repo/sub/./"), tmp.join("repo/sub"));
        assert_eq!(real_path(Path::new("/no/such/../place")), PathBuf::from("/no/place"));
        // A loop of links stops (git gives up after 32).
        link("loop2", "loop1");
        link("loop1", "loop2");
        let _ = real("loop1/x");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    #[cfg(unix)]
    fn an_older_gits_common_dir_is_made_absolute_exactly_as_git_itself_makes_it() {
        // In each layout, the answer a git before 2.31 gives (the option
        // printed back, the common dir as git writes it) reads as this git's
        // own --path-format=absolute answer does.
        let run = |dir: &Path, args: &[&str]| {
            let out = crate::run::git_write(dir, args).unwrap();
            assert!(out.ok(), "git {args:?} in {}: {}", dir.display(), out.err);
            out.text()
        };
        let tmp = std::env::temp_dir().join(format!("rift-where-{}", crate::patch::unique()));
        std::fs::create_dir_all(&tmp).unwrap();
        let tmp = tmp.canonicalize().unwrap();
        let mut folders = Vec::new();
        // A repository, a folder deep in it, and a linked worktree of it.
        let repo = tmp.join("repo");
        std::fs::create_dir_all(repo.join("a/b")).unwrap();
        run(&repo, &["init", "-q"]);
        std::fs::write(repo.join("a/b/f.txt"), "f\n").unwrap();
        run(&repo, &["add", "-A"]);
        run(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "one"]);
        run(&repo, &["worktree", "add", "-q", "--detach", &tmp.join("wt").display().to_string()]);
        folders.extend([repo.clone(), repo.join("a/b"), tmp.join("wt"), tmp.join("wt/a")]);
        // A repository whose git dir is elsewhere (a .git file names it), and
        // one whose .git is a link to another folder.
        let sep = tmp.join("sep");
        std::fs::create_dir_all(&sep).unwrap();
        std::fs::create_dir_all(tmp.join("store")).unwrap();
        run(&sep, &["init", "-q", &format!("--separate-git-dir={}", tmp.join("store/sep.git").display())]);
        std::fs::create_dir_all(sep.join("in")).unwrap();
        let linked = tmp.join("linked");
        std::fs::create_dir_all(linked.join("in")).unwrap();
        run(&tmp, &["init", "-q", "--bare", "store/linked.git"]);
        run(&tmp.join("store/linked.git"), &["config", "core.bare", "false"]);
        std::os::unix::fs::symlink("../store/linked.git", linked.join(".git")).unwrap();
        folders.extend([sep.clone(), sep.join("in"), linked.clone(), linked.join("in")]);
        let mut compared = 0;
        for dir in &folders {
            let text = run(dir, &["rev-parse", "--show-toplevel", "--git-common-dir", "--path-format=absolute", "--git-common-dir"]);
            let lines: Vec<&str> = text.lines().collect();
            if lines.contains(&NO_FORMAT) {
                // This git is older than 2.31 itself: nothing to compare with.
                continue;
            }
            let (top, written, absolute) = (lines[0], lines[1], lines[2]);
            let new = where_of(answer(&text), dir).unwrap().unwrap();
            assert_eq!(new, (PathBuf::from(top), absolute.to_string()), "{}", dir.display());
            let old = where_of(answer(&format!("{top}\n{written}\n{NO_FORMAT}\n{written}\n")), dir).unwrap().unwrap();
            assert_eq!(old, new, "{} ({written})", dir.display());
            compared += 1;
        }
        let new_enough = crate::run::version().is_some_and(|v| (v.major, v.minor) >= (2, 31));
        assert_eq!(compared, if new_enough { folders.len() } else { 0 }, "layouts compared with this git's own answer");
        // The common dir the links lead to names the repository.
        let (top, common) = where_of(answer(&run(&linked.join("in"), WHERE)), &linked.join("in")).unwrap().unwrap();
        assert_eq!((top, repo_from(PathBuf::new(), &common, "").name), (linked.clone(), "linked".to_string()));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_commits_time_in_utc_is_written_with_z_whatever_the_git() {
        assert_eq!(zulu("2026-01-02T03:04:05+00:00"), "2026-01-02T03:04:05Z");
        for same in ["2026-01-02T03:04:05Z", "2026-01-02T08:34:05+05:30", "2026-01-01T22:04:05-05:00", ""] {
            assert_eq!(zulu(same), same);
        }
        let repo = Repo {
            name: "x".into(),
            top: PathBuf::from("/x"),
            branch: None,
            initial: false,
            upstream: false,
            ahead: 0,
            behind: 0,
            head: None,
            base: "HEAD".into(),
        };
        let old = answer("c\u{0}c\u{0}s\u{0}T\u{0}2026-01-02T03:04:05+00:00\u{0}\n");
        assert_eq!(commit_of(&repo, "HEAD", old).unwrap().when, "2026-01-02T03:04:05Z");
    }

    #[test]
    fn the_diffs_that_compare_the_index_read_an_intent_to_add_file_as_not_in_it() {
        // `git add -N`: not staged, new against the index (git 2.19's
        // default, asked for so 2.15 to 2.18 answer the same). Never on a diff
        // from the last commit to the files: those gits would leave the file
        // out of it.
        let has = |args: &[String]| args.iter().any(|a| a == ITA);
        assert!(has(&crate::review::diff_args("A", "HEAD", &[])) && has(&crate::review::diff_args("B", "HEAD", &[])));
        assert!(!has(&crate::review::diff_args("C", "HEAD", &[])));
        assert!(has(&file_diff_args(&Source::Todo, "HEAD", "f", None, 3)) && has(&file_diff_args(&Source::Staged, "HEAD", "f", None, 3)));
        assert!(!has(&file_diff_args(&Source::Diff, "HEAD", "f", None, 3)));
        assert!(!has(&file_diff_args(&Source::Show("HEAD".into()), "HEAD", "f", None, 3)));
        let jobs = |s: Source| listing_jobs(&s, "HEAD");
        // diff: its own numstat is from the last commit (C), then C, A, B.
        assert_eq!(jobs(Source::Diff).iter().map(|j| has(j)).collect::<Vec<_>>(), [false, false, true, true]);
        assert_eq!(jobs(Source::Todo).iter().map(|j| has(j)).collect::<Vec<_>>(), [true, false, true, true]);
        assert_eq!(jobs(Source::Staged).iter().map(|j| has(j)).collect::<Vec<_>>(), [true, true, true]);
        assert!(jobs(Source::Show("HEAD".into())).iter().all(|j| !has(j)));
    }
}
