//! Running `git`. Everything Rift knows about a repository comes from the git
//! program, never a library, so it behaves exactly as the person's own git
//! does (their config, their hooks, their worktrees).
use crate::err::{Code, Error, Result};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Flags on every read: they stop git writing anything under .git. Without
/// them a status refreshes the index, the folder watch sees the write, and
/// the next refresh starts all over again (RAM learned this the hard way).
/// `safe.bareRepository=explicit` keeps a bare repo inside a clone from
/// running its filters.
const READ: &[&str] = &[
    "--no-optional-locks",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "safe.bareRepository=explicit",
];

pub struct Out {
    pub code: i32,
    pub out: Vec<u8>,
    pub err: String,
}

impl Out {
    pub fn ok(&self) -> bool {
        self.code == 0
    }
    /// stdout as text. A path git prints that isn't UTF-8 keeps a marker
    /// character rather than failing the whole read.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.out).into_owned()
    }
    /// The last line of stderr, which is where git puts the reason.
    pub fn why(&self) -> String {
        self.err.trim().lines().last().unwrap_or("").to_string()
    }
}

/// The git to run: the one on PATH, as a shell would find it. On macOS
/// `/usr/bin/git` isn't git but Apple's stub, which on every call looks up
/// the active developer folder (xcode-select) and runs the git inside it:
/// that costs about 15 ms a call, and far more when several run at once.
/// Rift looks it up once, the stub's own way ($DEVELOPER_DIR, else the
/// folder xcode-select points at), and runs that git itself. Anything else
/// on PATH (Homebrew's git, a Linux git) is run as it is.
fn program() -> &'static OsStr {
    static GIT: std::sync::OnceLock<std::ffi::OsString> = std::sync::OnceLock::new();
    GIT.get_or_init(|| real_git().unwrap_or_else(|| "git".into()))
}

#[cfg(target_os = "macos")]
fn real_git() -> Option<std::ffi::OsString> {
    use std::os::unix::fs::PermissionsExt;
    let runnable = |p: &Path| std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false);
    // What a shell would run.
    let first = std::env::var_os("PATH")?;
    let found = std::env::split_paths(&first).map(|d| d.join("git")).find(|p| runnable(p))?;
    if found != Path::new("/usr/bin/git") {
        return None;
    }
    let developer = match std::env::var_os("DEVELOPER_DIR").filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => std::fs::read_link("/var/db/xcode_select_link").ok()?,
    };
    let git = developer.join("usr/bin/git");
    runnable(&git).then(|| git.into_os_string())
}

#[cfg(not(target_os = "macos"))]
fn real_git() -> Option<std::ffi::OsString> {
    None
}

/// Runs git in `cwd` with Rift's read flags in front.
pub fn git<S: AsRef<OsStr>>(cwd: &Path, args: &[S]) -> Result<Out> {
    let mut cmd = Command::new(program());
    cmd.args(READ);
    cmd.args(args);
    cmd.current_dir(cwd);
    at(cmd, cwd)
}

/// Runs git without the read flags, for commands that must write (apply).
pub fn git_write<S: AsRef<OsStr>>(cwd: &Path, args: &[S]) -> Result<Out> {
    let mut cmd = Command::new(program());
    cmd.args(args);
    cmd.current_dir(cwd);
    at(cmd, cwd)
}

/// Runs git without the read flags, with INPUT on its stdin (hash-object
/// --stdin, update-index --index-info).
pub fn git_input<S: AsRef<OsStr>>(cwd: &Path, args: &[S], input: &[u8]) -> Result<Out> {
    use std::io::Write;
    use std::process::Stdio;
    let mut cmd = Command::new(program());
    cmd.args(args);
    cmd.current_dir(cwd);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::new(Code::NoGit, "git isn't installed, or isn't on PATH")
                .help("Rift reads repositories by running git itself"))
        }
        Err(e) => return Err(Error::new(Code::GitFailed, format!("can't run git: {e}")).at(cwd.display().to_string())),
    };
    // Written from a thread of its own, so a big input can't fill the pipe
    // while git is waiting to be read.
    let mut stdin = child.stdin.take();
    let data = input.to_vec();
    let writer = std::thread::spawn(move || {
        if let Some(s) = stdin.as_mut() {
            let _ = s.write_all(&data);
        }
        drop(stdin);
    });
    let o = child.wait_with_output().map_err(|e| Error::new(Code::GitFailed, format!("can't run git: {e}")))?;
    let _ = writer.join();
    Ok(Out { code: o.status.code().unwrap_or(-1), out: o.stdout, err: String::from_utf8_lossy(&o.stderr).into_owned() })
}

fn at(mut cmd: Command, cwd: &Path) -> Result<Out> {
    let began = std::time::Instant::now();
    let out = cmd.output();
    if crate::timing::on() {
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        crate::timing::took(&format!("git {}", args.join(" ")), began);
    }
    match out {
        Ok(o) => Ok(Out {
            code: o.status.code().unwrap_or(-1),
            out: o.stdout,
            err: String::from_utf8_lossy(&o.stderr).into_owned(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Error::new(
            Code::NoGit,
            "git isn't installed, or isn't on PATH",
        )
        .help("Rift reads repositories by running git itself")),
        Err(e) => Err(Error::new(Code::GitFailed, format!("can't run git: {e}")).at(cwd.display().to_string())),
    }
}

/// Fails with git's own reason. `what` names the step, for the message.
pub fn need(out: Out, what: &str, at: &Path) -> Result<Out> {
    if out.ok() {
        return Ok(out);
    }
    let why = out.why();
    Err(Error::new(
        Code::GitFailed,
        if why.is_empty() { format!("{what} failed") } else { format!("{what}: {why}") },
    )
    .at(at.display().to_string()))
}

/// The folder must be there and be a folder; its real path comes back, so
/// every path Rift prints agrees (on macOS /tmp is really /private/tmp).
pub fn folder(path: &str) -> Result<PathBuf> {
    let p = Path::new(path);
    if !p.exists() {
        return Err(Error::new(Code::NoFolder, format!("no such folder: {path}")));
    }
    if !p.is_dir() {
        return Err(Error::new(Code::NoFolder, format!("not a folder: {path}")));
    }
    p.canonicalize().map_err(|e| crate::err::io(&format!("can't read {path}"), e))
}

// ---------------------------------------------------------------- side by side

/// Several git reads that don't depend on each other, run side by side: one
/// thread each, and the answers in the order they were added. A scan's status
/// and its diffs, a diff's text and the two versions it colours, the roots of
/// one `rift scan`: none of them has to wait for the others.
#[derive(Default)]
pub struct Batch {
    jobs: Vec<(PathBuf, Vec<String>)>,
}

impl Batch {
    pub fn new() -> Self {
        Batch::default()
    }

    /// Adds a read (with Rift's read flags) to run in CWD; the number that
    /// comes back is its place in `run`'s answers.
    pub fn add<S: AsRef<str>>(&mut self, cwd: &Path, args: &[S]) -> usize {
        self.jobs.push((cwd.to_path_buf(), args.iter().map(|a| a.as_ref().to_string()).collect()));
        self.jobs.len() - 1
    }

    /// Runs them all and waits for every one.
    pub fn run(self) -> Vec<Result<Out>> {
        let jobs = self.jobs;
        if jobs.len() <= 1 {
            return jobs.iter().map(|(cwd, args)| git(cwd, args)).collect();
        }
        std::thread::scope(|s| {
            let handles: Vec<_> = jobs.iter().map(|(cwd, args)| s.spawn(move || git(cwd, args))).collect();
            handles.into_iter().map(|h| h.join().expect("a git thread panicked")).collect()
        })
    }
}

/// Runs WORK side by side (one thread each), answers in order.
pub fn each<T: Send, W: FnOnce() -> T + Send>(work: Vec<W>) -> Vec<T> {
    if work.len() <= 1 {
        return work.into_iter().map(|w| w()).collect();
    }
    std::thread::scope(|s| {
        let handles: Vec<_> = work.into_iter().map(|w| s.spawn(w)).collect();
        handles.into_iter().map(|h| h.join().expect("a thread panicked")).collect()
    })
}
