//! Running `git`. Everything Rift knows about a repository comes from the git
//! program, never a library, so it behaves exactly as the person's own git
//! does (their config, their hooks, their worktrees), except for the few
//! settings that would change what git writes where Rift reads it: those are
//! set back to git's defaults on every call (`PINS`, `UNSET`). And the
//! repository is always the one of the folder git runs in, whatever git's
//! environment says (`UNSET`).
use crate::err::{Code, Error, Result};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Flags on every read: they stop git writing anything under .git. Without
/// them a status refreshes the index, the folder watch sees the write, and
/// the next refresh starts all over again (RAM learned this the hard way).
/// `core.fsmonitor=` (empty) turns git's file system monitor off on every
/// git that has one: from 2.36 an empty value is false, and 2.16 to 2.35
/// read the setting as the path of a hook program, where empty means none
/// (`false` there is a hook named false, which git runs on every read).
/// `safe.bareRepository=explicit` keeps a bare repo inside a clone from
/// running its filters (git 2.38 and newer: older ones don't know it).
const READ: &[&str] = &[
    "--no-optional-locks",
    "-c",
    "core.fsmonitor=",
    "-c",
    "safe.bareRepository=explicit",
];

/// Settings a person's or a repository's git config can hold that change
/// what git writes where Rift reads it, each set back to git's own default
/// for every git Rift runs (a `-c` beats every config file). Each one is
/// the default, so with none of them set nothing changes:
/// - core.quotePath: a name with odd characters is quoted in a patch's
///   headers (false writes it as it is, and the patch Rift hands on changes).
/// - diff.renames, status.renames: renames are found, and copies aren't, in
///   the diffs that don't say -M and in the status (whose renames otherwise
///   follow diff.renames), so the status and every diff agree on them.
/// - diff.ignoreSubmodules: a submodule's new commits and changes show (an
///   `ignore` in .gitmodules still counts, as it does by default).
/// - diff.submodule: a submodule's change is its two "Subproject commit"
///   lines, not a log of its commits or a diff of its files.
/// - diff.suppressBlankEmpty: an empty unchanged line keeps its space, so it
///   still reads as a line of its hunk.
/// - log.showSignature: no signature check ahead of git show's answer.
/// - log.showRoot: a repository's first commit shows what it added.
/// - i18n.logOutputEncoding: a commit's subject comes as UTF-8
///   (i18n.commitEncoding would re-encode it too).
/// - apply.whitespace, apply.ignoreWhitespace: git apply makes a change
///   exactly as it is (fix would change its lines and error refuse them;
///   ignoring whitespace would match lines that differ), so what lands is
///   what Rift showed, and the same patch backwards puts it all back.
///
/// What only says how much to show is pinned by each command's own options
/// (-U, --inter-hunk-context, --no-color, --no-ext-diff, --no-textconv, the
/// prefixes, -uall). Settings that are the person's view of their files are
/// left as they are: the diff algorithm, which files are binary, line ends
/// and filters, rename limits, the length of short ids.
const PINS: &[&str] = &[
    "-c",
    "core.quotePath=true",
    "-c",
    "diff.renames=true",
    "-c",
    "status.renames=true",
    "-c",
    "diff.ignoreSubmodules=none",
    "-c",
    "diff.submodule=short",
    "-c",
    "diff.suppressBlankEmpty=false",
    "-c",
    "log.showSignature=false",
    "-c",
    "log.showRoot=true",
    "-c",
    "i18n.logOutputEncoding=UTF-8",
    "-c",
    "apply.whitespace=warn",
    "-c",
    "apply.ignoreWhitespace=no",
];

/// Variables of git's environment that would override what Rift asks for,
/// taken out: GIT_DIFF_OPTS (its -uN beats every diff's own -U, so a -U0
/// read would have context lines), GIT_LITERAL_PATHSPECS (a `:(literal)x`
/// would be a name of its own and match nothing) and GIT_ICASE_PATHSPECS (a
/// name would match others that differ only in case, and git add or git
/// checkout would take those too).
///
/// And the ones that say which repository git works on: Rift always names
/// its own, by the folder it runs git in, so the repository, work tree,
/// index and objects are always that folder's, wherever Rift itself was
/// started. A git hook (or a shell one of them started) has some of these
/// set for its own repository: a partial commit's pre-commit hook has
/// GIT_INDEX_FILE pointing at the commit's temporary index, a server's
/// hooks have GIT_DIR=`.` (in any other folder, that folder), a pre-receive
/// hook GIT_OBJECT_DIRECTORY at the push's quarantine. They are the
/// variables `git rev-parse --local-env-vars` lists, the ones git itself
/// takes out when it runs a command in another repository (a submodule's),
/// and as git does there, the config given with `git -c`
/// (GIT_CONFIG_PARAMETERS, GIT_CONFIG_COUNT and its GIT_CONFIG_KEY_n and
/// GIT_CONFIG_VALUE_n) stays: it is the person's config, as their config
/// files are. Also left as they are: GIT_CEILING_DIRECTORIES and
/// GIT_DISCOVERY_ACROSS_FILESYSTEM (they only stop git's search for the
/// folder's repository, never pick another), GIT_NAMESPACE (only the
/// commands that serve a repository to others read it), GIT_QUARANTINE_PATH
/// (it only forbids moving a ref, which Rift never does) and GIT_EXEC_PATH
/// (which of git's own programs run).
const UNSET: &[&str] = &[
    "GIT_DIFF_OPTS",
    "GIT_LITERAL_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    // The repository, its work tree, its index and its objects.
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    // What the repository's history is made of: grafts, replacements, where
    // a shallow clone's history stops.
    "GIT_GRAFT_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_SHALLOW_FILE",
    // The hook's own folder inside its repository, and the file git config
    // alone reads.
    "GIT_PREFIX",
    "GIT_CONFIG",
    // The folder a command in a submodule names its paths from, which git
    // before 2.40 set for its own commands in submodules and lists among a
    // repository's variables: set, those gits refuse every command that
    // doesn't take it.
    "GIT_INTERNAL_SUPER_PREFIX",
];

/// A git command in CWD with Rift's pins (`PINS`) and environment: `UNSET`
/// taken out, and git's messages in English, whatever the person's language
/// (Rift reads some of them, "not a git repository" and git apply's reasons,
/// and quotes the rest beside its own English). GNU gettext reads LANGUAGE
/// ahead of LC_ALL, LC_MESSAGES and LANG, and C there means no translation,
/// so nothing but the messages changes: not the character set, and not the
/// locale git's filters and hooks run in.
fn command(cwd: &Path) -> Command {
    let mut cmd = Command::new(program());
    cmd.args(PINS);
    cmd.env("LANGUAGE", "C");
    for name in UNSET {
        cmd.env_remove(name);
    }
    cmd.current_dir(cwd);
    cmd
}

// ---------------------------------------------------------------- which git

/// The oldest git Rift works with, as (major, minor). Every git from here on
/// answers Rift as the newest gits do (where an older one lacks an option,
/// Rift gets the same answer without it: `scan::WHERE`, `scan::ITA`, the
/// fsmonitor pin in `READ`); an older git would answer some reads wrongly,
/// so Rift refuses it (`gate`) and uses none of its answers. Why this line:
/// `git --no-optional-locks` is 2.15 (without it a read can rewrite the
/// index under the folder watch, and no option or variable older gits know
/// says the same), and 2.15 and 2.16 before 2.16.3 write a file moved in
/// the work tree and added with `git add -N` into the status wrongly (the
/// old name alone, as a rename), which no other read puts right. 2.17 is
/// the first release with neither.
pub const OLDEST: (u32, u32) = (2, 17);

/// A git's version, as `git --version` says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    /// As git wrote it: "2.25.1", "2.45.1.windows.1".
    pub text: String,
}

/// The version in `git --version`'s answer: "git version 2.25.1", "git
/// version 2.39.5 (Apple Git-154)", "git version 2.45.1.windows.1", "git
/// version 2.43.0.rc1.5.gabcdef". None when it says no version Rift can
/// read (a wrapper that writes something else).
pub fn parse_version(answer: &str) -> Option<Version> {
    let word = answer.trim().strip_prefix("git version ")?.split_whitespace().next()?;
    let mut parts = word.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    Some(Version { major, minor, patch, text: word.to_string() })
}

/// This git's version, asked once per run (None when git can't be run, or
/// says no version Rift can read).
pub fn version() -> Option<&'static Version> {
    static V: std::sync::OnceLock<Option<Version>> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        let began = std::time::Instant::now();
        let out = command(Path::new("/")).arg("--version").output().ok()?;
        if crate::timing::on() {
            crate::timing::took("git --version", began);
        }
        parse_version(&String::from_utf8_lossy(&out.stdout))
    })
    .as_ref()
}

/// Whether git has shown it is new enough without being asked: one that
/// knows `rev-parse --path-format` (2.31, `scan::WHERE`) is. Asking costs a
/// process of its own (about 4 ms of a machine's time on macOS, where a
/// scan takes about 30), so the newer gits nearly everyone has are never
/// asked.
static NEW_ENOUGH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Says this git has shown it is new enough (`NEW_ENOUGH`).
pub fn new_enough() {
    NEW_ENOUGH.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Refuses a git older than `OLDEST`: `old_git`, saying both versions.
/// Nothing to ask once git has shown it is new enough (`new_enough`);
/// otherwise `git --version` says, once per run. A git whose version can't
/// be read is let through. Every write passes it first, and where a
/// repository is (`scan::where_of`, every command's first read) passes it
/// before any answer is used.
pub fn gate() -> Result<()> {
    if NEW_ENOUGH.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(());
    }
    refuse(version())
}

fn refuse(v: Option<&Version>) -> Result<()> {
    match v {
        Some(v) if (v.major, v.minor) < OLDEST => Err(Error::new(
            Code::OldGit,
            format!("rift needs git {}.{} or newer; this machine has git {}", OLDEST.0, OLDEST.1, v.text),
        )
        .help(format!(
            "{} is git {}: install git {}.{} or newer, or put a newer git ahead of it on PATH",
            which_git().display(),
            v.text,
            OLDEST.0,
            OLDEST.1
        ))),
        _ => Ok(()),
    }
}

/// Where the git Rift runs is: `program()`, found on PATH as a shell finds
/// it when that's a bare name.
fn which_git() -> PathBuf {
    let git = Path::new(program());
    if git.is_absolute() {
        return git.to_path_buf();
    }
    std::env::var_os("PATH")
        .and_then(|p| std::env::split_paths(&p).map(|d| d.join(git)).find(|p| p.is_file()))
        .unwrap_or_else(|| git.to_path_buf())
}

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
    let mut cmd = command(cwd);
    cmd.args(READ);
    cmd.args(args);
    at(cmd, cwd, false)
}

/// Runs git without the read flags, for commands that must write (apply).
pub fn git_write<S: AsRef<OsStr>>(cwd: &Path, args: &[S]) -> Result<Out> {
    let mut cmd = command(cwd);
    cmd.args(args);
    at(cmd, cwd, true)
}

/// Runs git without the read flags, with INPUT on its stdin (hash-object
/// --stdin, update-index --index-info).
pub fn git_input<S: AsRef<OsStr>>(cwd: &Path, args: &[S], input: &[u8]) -> Result<Out> {
    use std::io::Write;
    use std::process::Stdio;
    let mut cmd = command(cwd);
    cmd.args(args);
    gate()?;
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Err(not_started(cwd, e)),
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

/// Runs CMD and reads its answer. A git that writes (WRITE) runs only once
/// git's version has passed `gate`. A read runs at once: every command's
/// first read says where the repository is, and `scan::where_of` passes the
/// gate before Rift uses any answer.
fn at(mut cmd: Command, cwd: &Path, write: bool) -> Result<Out> {
    if write {
        gate()?;
    }
    let began = std::time::Instant::now();
    let out = cmd.output();
    if crate::timing::on() {
        // (Without the pins, which every call has.)
        let args: Vec<String> = cmd.get_args().skip(PINS.len()).map(|a| a.to_string_lossy().into_owned()).collect();
        crate::timing::took(&format!("git {}", args.join(" ")), began);
    }
    match out {
        Ok(o) => Ok(Out {
            code: o.status.code().unwrap_or(-1),
            out: o.stdout,
            err: String::from_utf8_lossy(&o.stderr).into_owned(),
        }),
        Err(e) => Err(not_started(cwd, e)),
    }
}

/// Why git didn't start in CWD. A folder that isn't there stops it just as
/// a git that isn't there does (the system says "no such file" for both), so
/// the folder is looked at first: one gone since Rift found it, or a top git
/// named that isn't there, is said as `folder` says it, and only a git that
/// can't be found is `no_git`.
fn not_started(cwd: &Path, e: std::io::Error) -> Error {
    if !cwd.is_dir() {
        let what = if cwd.exists() { "not a folder" } else { "no such folder" };
        return Error::new(Code::NoFolder, format!("{what}: {}", cwd.display()));
    }
    if e.kind() == std::io::ErrorKind::NotFound {
        return Error::new(Code::NoGit, "git isn't installed, or isn't on PATH").help("Rift reads repositories by running git itself");
    }
    Error::new(Code::GitFailed, format!("can't run git: {e}")).at(cwd.display().to_string())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn every_git_runs_with_the_pins_and_its_messages_in_english() {
        let cmd = command(Path::new("/"));
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), PINS.iter().map(OsStr::new).collect::<Vec<_>>());
        for pair in PINS.chunks(2) {
            assert!(pair[0] == "-c" && pair.len() == 2 && pair[1].contains('='), "{pair:?}");
        }
        let envs: HashMap<&OsStr, Option<&OsStr>> = cmd.get_envs().collect();
        assert_eq!(envs.get(OsStr::new("LANGUAGE")), Some(&Some(OsStr::new("C"))));
        for name in ["GIT_DIFF_OPTS", "GIT_LITERAL_PATHSPECS", "GIT_ICASE_PATHSPECS"] {
            assert_eq!(envs.get(OsStr::new(name)), Some(&None), "{name} is taken out");
        }
        // Each of UNSET taken out, and nothing else changed but LANGUAGE.
        for name in UNSET {
            assert_eq!(envs.get(OsStr::new(name)), Some(&None), "{name} is taken out");
        }
        assert_eq!(envs.len(), UNSET.len() + 1, "{envs:?}");
    }

    #[test]
    fn git_works_on_the_folders_own_repository_whatever_its_environment_says() {
        // The variables git itself says are a repository's own (the ones it
        // takes out to run a command in another repository) are all taken
        // out, but the config given with `git -c`, which git keeps there too.
        let out = git(Path::new("/"), &["rev-parse", "--local-env-vars"]).unwrap();
        assert!(out.ok(), "{}", out.err);
        let local: Vec<String> = out.text().lines().map(str::to_string).collect();
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_COMMON_DIR"] {
            assert!(local.iter().any(|l| l == name), "git lists {name}: {local:?}");
        }
        let kept = ["GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT"];
        for name in &local {
            assert_eq!(UNSET.contains(&name.as_str()), !kept.contains(&name.as_str()), "{name}");
        }
        for name in kept.iter().chain(&["GIT_CEILING_DIRECTORIES", "GIT_DISCOVERY_ACROSS_FILESYSTEM", "GIT_NAMESPACE", "GIT_EXEC_PATH"]) {
            assert!(!UNSET.contains(name), "{name} is left as it is");
        }
    }

    #[test]
    fn the_pins_beat_a_repositorys_own_config() {
        // Every pinned setting the other way round in a repository's own
        // config: the value git goes by is still git's default.
        let dir = std::env::temp_dir().join(format!("rift-pins-{}", crate::patch::unique()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(git_write(&dir, &["init", "-q"]).unwrap().ok());
        let other = [
            ("core.quotePath", "false"),
            ("diff.renames", "copies"),
            ("status.renames", "false"),
            ("diff.ignoreSubmodules", "all"),
            ("diff.submodule", "log"),
            ("diff.suppressBlankEmpty", "true"),
            ("log.showSignature", "true"),
            ("log.showRoot", "false"),
            ("i18n.logOutputEncoding", "ISO-8859-1"),
            ("apply.whitespace", "fix"),
            ("apply.ignoreWhitespace", "change"),
        ];
        for (key, value) in other {
            assert!(git_write(&dir, &["config", key, value]).unwrap().ok(), "{key}");
        }
        let pinned: HashMap<&str, &str> =
            PINS.iter().filter(|a| **a != "-c").map(|a| a.split_once('=').expect("key=value")).collect();
        assert_eq!(pinned.len(), other.len(), "each pin is set the other way here");
        for (key, value) in other {
            let file = git(&dir, &["config", "--local", "--get", key]).unwrap();
            assert_eq!(file.text().trim(), value, "{key} is in the repository's config");
            // Reads, writes and the runs with input alike.
            for (how, used) in [
                ("git", git(&dir, &["config", "--get", key]).unwrap()),
                ("git_write", git_write(&dir, &["config", "--get", key]).unwrap()),
                ("git_input", git_input(&dir, &["config", "--get", key], b"").unwrap()),
            ] {
                assert_eq!(used.text().trim(), pinned[key], "{key} through {how}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_gits_version_is_the_numbers_it_says_first() {
        let v = |s: &str| parse_version(s).map(|v| (v.major, v.minor, v.patch, v.text));
        let at = |a, b, c, t: &str| Some((a, b, c, t.to_string()));
        assert_eq!(v("git version 2.25.1\n"), at(2, 25, 1, "2.25.1"));
        assert_eq!(v("git version 2.54.0 (Apple Git-157)\n"), at(2, 54, 0, "2.54.0"));
        assert_eq!(v("git version 2.45.1.windows.1"), at(2, 45, 1, "2.45.1.windows.1"));
        assert_eq!(v("git version 2.43.0.rc1.5.gabcdef0"), at(2, 43, 0, "2.43.0.rc1.5.gabcdef0"));
        assert_eq!(v("git version 2.45.GIT"), at(2, 45, 0, "2.45.GIT"));
        assert_eq!(v("git version 2.30"), at(2, 30, 0, "2.30"));
        assert_eq!(v("  git version 1.8.3.1  \n"), at(1, 8, 3, "1.8.3.1"));
        assert_eq!(v("git version 10.2.0"), at(10, 2, 0, "10.2.0"));
        for none in ["", "git version", "git version \n", "git version x.y", "git version 2", "git version 2.x.1", "hub version 2.14.2", "2.30.1", "git: 'version' is not a git command"] {
            assert_eq!(v(none), None, "{none:?}");
        }
    }

    #[test]
    fn a_git_older_than_the_oldest_rift_works_with_is_refused_saying_both_versions() {
        let git = |text: &str| parse_version(&format!("git version {text}")).unwrap();
        let older = format!("{}.{}.9", OLDEST.0, OLDEST.1 - 1);
        let e = refuse(Some(&git(&older))).unwrap_err();
        assert_eq!(e.code, Code::OldGit);
        assert_eq!(e.message, format!("rift needs git {}.{} or newer; this machine has git {older}", OLDEST.0, OLDEST.1));
        let help = e.help.clone().unwrap_or_default();
        assert!(help.contains(&format!("is git {older}")) && help.contains(&which_git().display().to_string()), "{help}");
        assert_eq!((e.json()["code"].as_str(), e.json()["kind"].as_str()), (Some("old_git"), Some("error")));
        for old in ["1.8.3.1", "1.99.0", "2.0.0"] {
            assert_eq!(refuse(Some(&git(old))).unwrap_err().code, Code::OldGit, "{old}");
        }
        // The oldest itself, anything newer, and a git whose version can't
        // be read are let through.
        for fine in [format!("{}.{}", OLDEST.0, OLDEST.1), format!("{}.{}.0.rc0", OLDEST.0, OLDEST.1), format!("{}.{}.4", OLDEST.0, OLDEST.1 + 1), "2.54.0".into(), "3.0.0".into()] {
            assert!(refuse(Some(&git(&fine))).is_ok(), "{fine}");
        }
        assert!(refuse(None).is_ok());
    }

    #[test]
    fn this_git_says_its_version_once_and_is_new_enough() {
        let v = version().expect("git says its version");
        assert!(std::ptr::eq(v, version().unwrap()), "asked once, kept");
        let out = std::process::Command::new(program()).arg("--version").output().unwrap();
        assert_eq!(parse_version(&String::from_utf8_lossy(&out.stdout)).as_ref(), Some(v));
        assert!(gate().is_ok(), "this machine's git is {}", v.text);
        // Every runner passes the gate.
        assert!(git(Path::new("/"), &["--version"]).unwrap().ok());
        assert!(git_write(Path::new("/"), &["--version"]).unwrap().ok());
        assert!(git_input(Path::new("/"), &["--version"], b"").unwrap().ok());
    }

    #[test]
    fn reads_turn_the_file_system_monitor_off_with_a_value_every_git_reads_as_none() {
        // Empty: no hook program for git 2.16 to 2.35 (which read the setting
        // as a hook's path, and would run one named "false" on every read),
        // and false for 2.36 and newer (which read it as a yes or no first).
        let pins: Vec<&str> = READ.windows(2).filter(|w| w[0] == "-c").map(|w| w[1]).collect();
        assert!(pins.contains(&"core.fsmonitor="), "{pins:?}");
        let out = git(Path::new("/"), &["config", "--bool", "--get", "core.fsmonitor"]).unwrap();
        assert_eq!(out.text().trim(), "false", "{}", out.err);
    }

    #[test]
    fn a_folder_that_isnt_there_is_said_so_and_not_taken_for_a_missing_git() {
        // git can't start in a folder that isn't there (gone since Rift
        // found it, or a top git named that isn't), and the system says "no
        // such file" for that as for a git that isn't there: each runner
        // says it of the folder.
        let gone = std::env::temp_dir().join(format!("rift-gone-{} x ", crate::patch::unique()));
        let each = |dir: &Path| [git(dir, &["status"]), git_write(dir, &["status"]), git_input(dir, &["status"], b"")];
        for e in each(&gone) {
            let e = e.err().expect("git can't start there");
            assert_eq!((e.code, e.message.as_str(), e.help.as_deref()), (Code::NoFolder, format!("no such folder: {}", gone.display()).as_str(), None));
        }
        // Where the folder was, a file.
        std::fs::write(&gone, "x").unwrap();
        for e in each(&gone) {
            let e = e.err().expect("git can't start there");
            assert_eq!((e.code, e.message), (Code::NoFolder, format!("not a folder: {}", gone.display())));
        }
        std::fs::remove_file(&gone).unwrap();
        // A folder that is there: git runs.
        std::fs::create_dir(&gone).unwrap();
        for out in each(&gone) {
            assert!(out.is_ok(), "{:?}", out.err().map(|e| e.message));
        }
        std::fs::remove_dir(&gone).unwrap();
    }
}
