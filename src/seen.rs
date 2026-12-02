//! Since you last looked.
//!
//! When you say you've reviewed a file (or all of a repository), Rift records
//! the files as they are then, as a git tree, in a ref of this worktree's
//! own: `refs/worktree/rift/seen`. "Since you last looked" is the difference
//! between that tree and the files as they are now, new files included. The
//! ref is the whole record: it lives in the repository the files are in, it
//! moves only when you say so, and without it "since you last looked" is the
//! same as "since the last commit". `git log --all` doesn't list it (it is a
//! tree, not a commit) and `git gc` keeps what it points at.
use crate::err::{Code, Error, Result};
use crate::run::{git, git_index, git_write, need};
use crate::scan::{self, File, Repo};
use std::collections::HashMap;
use std::path::PathBuf;

pub const REF: &str = "refs/worktree/rift/seen";

/// New files bigger than this aren't copied into the repository's objects
/// just to compare them (git keeps a copy of everything it adds), so they
/// don't show in "since you last looked". "Since the last commit" lists them.
const BIG: u64 = 8 << 20;

/// The reviewed tree, if one was recorded and git still has it.
pub fn tree(repo: &Repo) -> Option<String> {
    tree_at(repo, 0)
}

/// The tree of the review BACK rounds before the last (0 is the last). Each
/// review is a round: the ref keeps its own history (a reflog), so earlier
/// rounds can be compared with too.
pub fn tree_at(repo: &Repo, back: u32) -> Option<String> {
    let at = if back == 0 { REF.to_string() } else { format!("{REF}@{{{back}}}") };
    let out = git(&repo.top, &["rev-parse", "-q", "--verify", &format!("{at}^{{tree}}")]).ok()?;
    if !out.ok() {
        return None;
    }
    let t = out.text().trim().to_string();
    (!t.is_empty()).then_some(t)
}

/// One round of review: its tree, when, and what it said.
pub struct Round {
    pub tree: String,
    pub when: u64,
    pub what: String,
}

/// Every round, the last first, as the ref's own history has them.
pub fn rounds(repo: &Repo) -> Vec<Round> {
    let Ok(out) = git(&repo.top, &["rev-parse", "--path-format=absolute", "--git-path", &format!("logs/{REF}")]) else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(out.text().trim()) else { return Vec::new() };
    let mut rounds: Vec<Round> = text
        .lines()
        .filter_map(|line| {
            // "old new Name <email> 1796199081 +0530\tmessage"
            let (head, what) = line.split_once('\t').unwrap_or((line, ""));
            let mut parts = head.split(' ');
            let _old = parts.next()?;
            let new = parts.next()?.to_string();
            let when = head.rsplit(' ').nth(1).and_then(|t| t.parse::<u64>().ok()).unwrap_or(0);
            Some(Round { tree: new, when, what: what.trim_start_matches("rift: ").to_string() })
        })
        .collect();
    rounds.reverse();
    rounds
}

/// How many rounds back a repository can go for BACK: one with fewer
/// reviews than that compares with its first one (one never reviewed, with
/// the last commit), so stepping back through one repository's reviews
/// doesn't leave the others with nothing to show.
pub fn back_here(repo: &Repo, back: u32) -> u32 {
    if back == 0 {
        return 0;
    }
    back.min((rounds(repo).len() as u32).saturating_sub(1))
}

/// What "since you last looked" compares with: the reviewed tree (BACK
/// rounds ago, or the first one when there were fewer), else the last commit
/// (the empty tree in a repository with no commit).
pub fn base(repo: &Repo, back: u32) -> Result<String> {
    Ok(tree_at(repo, back_here(repo, back)).unwrap_or_else(|| repo.base.clone()))
}

/// An index file of Rift's own in /tmp, removed when it goes out of scope.
pub struct Index {
    pub path: PathBuf,
}

impl Drop for Index {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// In Rift's own folder (yours alone), not loose in /tmp.
fn temp_index() -> Result<Index> {
    let dir = crate::patch::keep_dir()?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok(Index { path: dir.join(format!("index-{}-{nanos}", std::process::id())) })
}

/// The files as they are now, in an index of Rift's own: a copy of the
/// repository's index with the working tree added to it (new files too,
/// ignored ones not). The repository's own index is never written.
pub fn worktree(repo: &Repo) -> Result<Index> {
    let ix = temp_index()?;
    let real = need(
        git(&repo.top, &["rev-parse", "--path-format=absolute", "--git-path", "index"])?,
        "git rev-parse",
        &repo.top,
    )?;
    let real = PathBuf::from(real.text().trim());
    if real.exists() {
        std::fs::copy(&real, &ix.path).map_err(|e| crate::err::io("can't copy the index", e))?;
    }
    let mut args: Vec<String> = vec!["add".into(), "-A".into(), "--".into(), ".".into()];
    for big in big_new_files(repo)? {
        args.push(format!(":(exclude,literal){big}"));
    }
    need(git_index(&repo.top, &ix.path, &args)?, "git add", &repo.top)?;
    Ok(ix)
}

/// New files (not ignored, not in the index) too big to copy.
fn big_new_files(repo: &Repo) -> Result<Vec<String>> {
    let out = need(git(&repo.top, &["ls-files", "-o", "--exclude-standard", "-z"])?, "git ls-files", &repo.top)?;
    Ok(out
        .text()
        .split('\0')
        .filter(|p| !p.is_empty())
        .filter(|p| std::fs::metadata(repo.top.join(p)).map(|m| m.len() > BIG).unwrap_or(false))
        .map(str::to_string)
        .collect())
}

/// The files that changed since you last looked, with their letters and
/// counts.
pub fn files(repo: &Repo, back: u32) -> Result<Vec<File>> {
    let base = base(repo, back)?;
    let ix = worktree(repo)?;
    let names = need(
        git_index(&repo.top, &ix.path, &["diff", "--cached", "-M", "--name-status", "-z", "--no-ext-diff", &base])?,
        "git diff",
        &repo.top,
    )?;
    let mut files = scan::name_status(&names.text());
    let mut stats: HashMap<String, (u32, u32, bool)> = HashMap::new();
    let out = git_index(&repo.top, &ix.path, &["diff", "--cached", "-M", "--numstat", "-z", "--no-ext-diff", &base])?;
    if out.ok() {
        scan::numstat(&out.text(), &mut stats);
    }
    for f in &mut files {
        if let Some(&(add, del, binary)) = stats.get(&f.path) {
            f.add = add;
            f.del = del;
            f.binary = binary;
        }
    }
    // Whether a file is staged, new to git or in a conflict is git's own
    // status, whatever is compared: the panel leaves a staged file's change
    // to git when asked to throw it away, as it does since the last commit.
    if let Ok(now) = scan::worktree_files(repo) {
        for f in &mut files {
            if let Some(w) = now.iter().find(|w| w.path == f.path) {
                f.staged = w.staged;
                f.untracked = w.untracked;
                f.conflict = w.conflict;
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// One file's diff since you last looked.
pub fn file_diff(repo: &Repo, file: &File, context: u32, back: u32) -> Result<String> {
    let base = base(repo, back)?;
    let ix = worktree(repo)?;
    let ctx = format!("-U{context}");
    let mut args: Vec<&str> =
        vec!["diff", "--cached", "-M", &ctx, "--no-ext-diff", "--no-textconv", "--no-color", &base, "--", &file.path];
    // A rename is one change across two paths.
    if let Some(old) = &file.old_path {
        args.push(old);
    }
    Ok(need(git_index(&repo.top, &ix.path, &args)?, "git diff", &repo.top)?.text())
}

/// The file as you last looked at it, for the colours.
pub fn old_text(repo: &Repo, file: &File, back: u32) -> Option<String> {
    if file.status == 'A' {
        return None;
    }
    let path = file.old_path.clone().unwrap_or_else(|| file.path.clone());
    scan::show_text(repo, &format!("{}:{path}", base(repo, back).ok()?))
}

/// Records the files as they are now as reviewed: all of them, or only
/// PATHS (the rest stay as they were reviewed before). The tree it replaced
/// comes back, so the panel can put it back (Rift's undo).
pub fn mark(repo: &Repo, paths: &[String]) -> Result<(Option<String>, String)> {
    let before = tree(repo);
    let ix = if paths.is_empty() {
        worktree(repo)?
    } else {
        let ix = temp_index()?;
        let from = before.clone().unwrap_or_else(|| repo.base.clone());
        need(git_index(&repo.top, &ix.path, &["read-tree", &from])?, "git read-tree", &repo.top)?;
        // Only the paths git can match: one that is neither on disk nor in
        // the reviewed tree (a rename's old name, already gone) is left out,
        // since git refuses a pathspec that matches nothing.
        let mut args: Vec<String> = vec!["add".into(), "-A".into(), "--".into()];
        let mut any = false;
        for p in paths {
            if p.is_empty() || p.starts_with('/') || p.split('/').any(|x| x == "..") {
                return Err(Error::new(Code::BadArgs, format!("that path leads outside the folder: {p}")));
            }
            let known = repo.top.join(p).symlink_metadata().is_ok()
                || git_index(&repo.top, &ix.path, &["ls-files", "--", &format!(":(literal){p}")])
                    .map(|o| o.ok() && !o.text().trim().is_empty())
                    .unwrap_or(false);
            if known {
                args.push(format!(":(literal){p}"));
                any = true;
            }
        }
        if any {
            need(git_index(&repo.top, &ix.path, &args)?, "git add", &repo.top)?;
        }
        ix
    };
    let t = need(git_index(&repo.top, &ix.path, &["write-tree"])?, "git write-tree", &repo.top)?.text().trim().to_string();
    let what = match paths.len() {
        0 => "reviewed everything".to_string(),
        1 => format!("reviewed {}", paths[0]),
        n => format!("reviewed {n} paths"),
    };
    set(repo, Some(&t), &what)?;
    Ok((before, t))
}

/// Puts the reviewed tree back to TREE (WHAT says why, in the ref's own
/// history), or forgets it and its history (None).
pub fn set(repo: &Repo, tree: Option<&str>, what: &str) -> Result<()> {
    let msg = format!("rift: {what}");
    let out = match tree {
        Some(t) => git_write(&repo.top, &["update-ref", "--create-reflog", "-m", &msg, REF, t])?,
        None => git_write(&repo.top, &["update-ref", "-d", REF])?,
    };
    need(out, "git update-ref", &repo.top)?;
    Ok(())
}
