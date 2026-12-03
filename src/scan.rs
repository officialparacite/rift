//! What changed, and in which files.
//!
//! Three sources, the panel's three views: everything not committed yet
//! (`diff`: the last commit against the files, the way `git diff HEAD` and
//! `hunk diff` show it), what's left to review (`todo`: the index against the
//! files, `git diff`, since reviewed is staged), and one commit's own change
//! (`show`, the way `git show` and `hunk show` do). All of it comes straight
//! out of git.
use crate::err::{Code, Error, Result};
use crate::run::{git, need};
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
}

#[derive(Debug, Clone)]
pub struct Commit {
    pub id: String,
    pub short: String,
    pub subject: String,
    pub author: String,
    pub when: String,
}

/// Which change Rift is looking at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Everything not committed yet, staged (reviewed) or not.
    Diff,
    /// What's left to review: the index against the files.
    Todo,
    /// One commit's own change.
    Show(String),
}

impl Source {
    pub fn name(&self) -> &'static str {
        match self {
            Source::Diff => "diff",
            Source::Todo => "todo",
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

/// The repository a folder is in, or None when it isn't in one. A folder
/// outside a repository isn't an error: changes get there through Rift, and
/// the panel says so.
pub fn repo_at(dir: &Path) -> Result<Option<Repo>> {
    let top = git(dir, &["rev-parse", "--show-toplevel"])?;
    if !top.ok() {
        // "not a git repository", or on a folder of its own filesystem
        // (Linux's /tmp is one) "not a git repository (or any parent up to
        // mount point /tmp)" with "Stopping at filesystem boundary" under it:
        // either way, no repository, which isn't an error.
        let all = top.err.to_lowercase();
        if all.contains("not a git repository") || all.contains("stopping at filesystem boundary") {
            return Ok(None);
        }
        let why = top.why();
        return Err(Error::new(Code::GitFailed, format!("git rev-parse: {why}")).at(dir.display().to_string()));
    }
    let top = PathBuf::from(top.text().trim());
    let common = need(git(dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?, "git rev-parse", dir)?;
    let common = common.text().trim().to_string();
    let base = common.strip_suffix("/.git").unwrap_or(&common);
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
    let status = need(
        git(dir, &["status", "--porcelain=v2", "--branch", "-z"])?,
        "git status",
        dir,
    )?;
    for field in status.text().split('\0') {
        head_line(field, &mut repo);
    }
    // With no commit there is no HEAD to compare with, so everything is
    // compared with the empty tree: then staged and unstaged changes both
    // show, which is what "since the last commit" means in a new repository.
    if repo.initial {
        let empty = need(git(dir, &["hash-object", "-t", "tree", "/dev/null"])?, "git hash-object", dir)?;
        repo.base = empty.text().trim().to_string();
    }
    Ok(Some(repo))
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

/// Everything not committed yet: staged, unstaged and untracked, with the
/// lines added and removed for each, and how many of them are reviewed.
pub fn worktree_files(repo: &Repo) -> Result<Vec<File>> {
    let mut files = status_files(repo)?;
    counts(repo, &mut files, &["diff", &repo.base, "-M", "--numstat", "-z"])?;
    review_counts(repo, &mut files)?;
    Ok(files)
}

/// What's left to review: the files with a change that isn't staged, with
/// the lines that change adds and removes (and, as since the last commit,
/// how much of each file is reviewed).
pub fn todo_files(repo: &Repo) -> Result<Vec<File>> {
    let mut files: Vec<File> = status_files(repo)?.into_iter().filter(|f| f.todo).collect();
    // Left to review is the index against the files: no rename across them.
    for f in &mut files {
        f.old_path = None;
        if f.status == 'R' {
            f.status = 'M';
        }
    }
    counts(repo, &mut files, &["diff", "--numstat", "-z"])?;
    review_counts(repo, &mut files)?;
    Ok(files)
}

/// How much of each file's change since the last commit is reviewed.
fn review_counts(repo: &Repo, files: &mut [File]) -> Result<()> {
    let all = crate::review::counts(repo, files)?;
    for f in files.iter_mut() {
        if let Some(&(changed, reviewed)) = all.get(&f.path) {
            f.changed = Some(changed);
            f.reviewed = Some(reviewed);
        }
    }
    Ok(())
}


/// The counts git's numstat (ARGS) gives each of FILES; a file nobody added
/// yet counts its own lines.
fn counts(repo: &Repo, files: &mut [File], args: &[&str]) -> Result<()> {
    let dir = &repo.top;
    let mut stats: HashMap<String, (u32, u32, bool)> = HashMap::new();
    let out = git(dir, args)?;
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
    Ok(())
}

/// git's own list of what isn't committed, each file once.
fn status_files(repo: &Repo) -> Result<Vec<File>> {
    let dir = &repo.top;
    // -uall lists the files in a new folder, not just the folder.
    let status = need(git(dir, &["status", "--porcelain=v2", "-z", "-uall"])?, "git status", dir)?;
    let text = status.text();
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
            });
            continue;
        }
        if let Some(rest) = field.strip_prefix("u ") {
            // "u XY sub m1 m2 m3 mW h1 h2 h3 path": the path is the tenth.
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
            });
            continue;
        }
        if let Some(rest) = field.strip_prefix("1 ") {
            let mut parts = rest.splitn(8, ' ');
            let xy = parts.next().unwrap_or("..");
            let path = parts.nth(6).unwrap_or("").to_string();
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
            });
            continue;
        }
        if let Some(rest) = field.strip_prefix("2 ") {
            // A rename: its old path is the field right after this one.
            let mut parts = rest.splitn(9, ' ');
            let xy = parts.next().unwrap_or("..");
            let path = parts.nth(7).unwrap_or("").to_string();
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
            });
        }
    }
    Ok(files)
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

/// One commit: what it says about itself.
pub fn commit_of(repo: &Repo, rev: &str) -> Result<Commit> {
    let dir = &repo.top;
    let out = git(dir, &["show", "-s", "--format=%H%x00%h%x00%s%x00%an%x00%aI", rev])?;
    if !out.ok() {
        return Err(Error::new(Code::NoSuchFile, format!("no such commit: {rev}"))
            .help("a commit, a branch or a tag; HEAD is the last commit")
            .at(dir.display().to_string()));
    }
    let text = out.text();
    let mut parts = text.trim_end().split('\0');
    Ok(Commit {
        id: parts.next().unwrap_or("").to_string(),
        short: parts.next().unwrap_or("").to_string(),
        subject: parts.next().unwrap_or("").to_string(),
        author: parts.next().unwrap_or("").to_string(),
        when: parts.next().unwrap_or("").to_string(),
    })
}

/// The files one commit changed. The first commit in a repository works too:
/// `git show` compares it with nothing.
pub fn commit_files(repo: &Repo, rev: &str) -> Result<Vec<File>> {
    let dir = &repo.top;
    let names = need(
        git(dir, &["show", "--format=", "--name-status", "-z", rev])?,
        "git show",
        dir,
    )?;
    let mut files = name_status(&names.text());
    let mut stats = HashMap::new();
    let out = git(dir, &["show", "--format=", "--numstat", "-z", rev])?;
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
    Ok(files)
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
        });
    }
    files
}

/// The unified diff of one file. An untracked file has nothing to compare
/// with, so its own text is written as one all-added hunk.
pub fn file_diff(repo: &Repo, source: &Source, file: &File, context: u32) -> Result<String> {
    let dir = &repo.top;
    let ctx = format!("-U{context}");
    // A path is a path, whatever characters it has.
    let lit = format!(":(literal){}", file.path);
    let lit_old = file.old_path.as_ref().map(|o| format!(":(literal){o}"));
    match source {
        Source::Diff | Source::Todo => {
            // An untracked file isn't in the repository at all, so git has
            // nothing to compare: its own text is the whole change.
            if file.untracked {
                return Ok(added_whole(&dir.join(&file.path), &file.path));
            }
            let mut args: Vec<&str> = vec!["diff"];
            if matches!(source, Source::Diff) {
                args.extend([repo.base.as_str(), "-M"]);
            }
            args.extend([
                ctx.as_str(),
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--",
                &lit,
            ]);
            // A rename is one change across two paths: with only the new one
            // git would call it a new file.
            if let (Source::Diff, Some(old)) = (source, &lit_old) {
                args.push(old);
            }
            let out = need(git(dir, &args)?, "git diff", dir)?;
            Ok(out.text())
        }
        Source::Show(rev) => {
            let mut args: Vec<&str> = vec![
                "show",
                "--format=",
                &ctx,
                "-M",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                rev,
                "--",
                &lit,
            ];
            if let Some(old) = &lit_old {
                args.push(old);
            }
            let out = need(git(dir, &args)?, "git show", dir)?;
            Ok(out.text())
        }
    }
}

/// A file with no earlier version, as git writes its diff: the headers of a
/// new file (with its mode), then every line added. An empty file is the
/// headers alone; a binary one has no text to show, so nothing.
fn added_whole(path: &Path, name: &str) -> String {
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

/// The file as it was and as it is, for the colors. Either can be missing (a
/// file that was just added, or just deleted).
pub fn versions(repo: &Repo, source: &Source, file: &File) -> (Option<String>, Option<String>) {
    let dir = &repo.top;
    let old_path = file.old_path.clone().unwrap_or_else(|| file.path.clone());
    match source {
        Source::Diff => {
            let old = if repo.initial || file.untracked || file.status == 'A' {
                None
            } else {
                show(repo, &format!("{}:{old_path}", repo.base))
            };
            let new = if file.status == 'D' {
                None
            } else {
                std::fs::read(dir.join(&file.path)).ok().and_then(text_of)
            };
            (old, new)
        }
        Source::Todo => {
            let old = if file.untracked { None } else { show(repo, &format!(":{}", file.path)) };
            let new = if file.status == 'D' { None } else { std::fs::read(dir.join(&file.path)).ok().and_then(text_of) };
            (old, new)
        }
        Source::Show(rev) => {
            let old = if file.status == 'A' { None } else { show(repo, &format!("{rev}^:{old_path}")) };
            let new = if file.status == 'D' { None } else { show(repo, &format!("{rev}:{}", file.path)) };
            (old, new)
        }
    }
}

fn show(repo: &Repo, what: &str) -> Option<String> {
    let out = git(&repo.top, &["show", what]).ok()?;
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

fn text_of(bytes: Vec<u8>) -> Option<String> {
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
}
