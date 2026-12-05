//! One error type for the whole program.
//!
//! Every failure carries a short code the panel can branch on, a sentence for
//! a person, and sometimes a line of help. In a terminal it is drawn the way
//! rustc and nushell draw theirs (miette); asked for JSON, it comes back as
//! `{"rift":1,"kind":"error",...}` so the panel can show it without parsing
//! prose.
use serde::Serialize;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// The arguments don't make sense.
    BadArgs,
    /// No such folder, or it isn't a folder.
    NoFolder,
    /// The folder isn't in a git repository.
    NotARepo,
    /// `git` itself said no.
    GitFailed,
    /// git isn't installed.
    NoGit,
    /// The git on this machine is older than the oldest Rift works with
    /// (`run::OLDEST`): it would answer some reads wrongly, so Rift runs none.
    OldGit,
    /// No such file in that folder or commit.
    NoSuchFile,
    /// No such commit: a --rev that names none, or one further back than
    /// the repository goes.
    NoCommit,
    /// A rift message that doesn't follow the protocol (a path leading out of
    /// the folder is one).
    BadMessage,
    /// `git apply` refused the change.
    ApplyFailed,
    /// Reading or writing a file went wrong.
    Io,
    /// The file is in a merge conflict: git (lazygit) settles that first.
    Conflict,
    /// The file changed since Rift changed it, so an undo would lose that.
    Changed,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::BadArgs => "bad_args",
            Code::NoFolder => "no_folder",
            Code::NotARepo => "not_a_repo",
            Code::GitFailed => "git_failed",
            Code::NoGit => "no_git",
            Code::OldGit => "old_git",
            Code::NoSuchFile => "no_such_file",
            Code::NoCommit => "no_commit",
            Code::BadMessage => "bad_message",
            Code::ApplyFailed => "apply_failed",
            Code::Io => "io",
            Code::Conflict => "conflict",
            Code::Changed => "changed",
        }
    }
}

/// What went wrong. `at` is the file or folder it happened in; `src` and
/// `span` mark the place in a pasted message, so miette can underline it.
#[derive(Debug, Clone)]
pub struct Error {
    pub code: Code,
    pub message: String,
    pub help: Option<String>,
    pub at: Option<String>,
    pub src: Option<(String, String)>,
    pub span: Option<(usize, usize)>,
}

impl Error {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Error { code, message: message.into(), help: None, at: None, src: None, span: None }
    }
    pub fn help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }
    pub fn at(mut self, at: impl Into<String>) -> Self {
        self.at = Some(at.into());
        self
    }
    /// The text a message was read from, and the characters to underline.
    pub fn span(mut self, name: impl Into<String>, text: impl Into<String>, start: usize, len: usize) -> Self {
        self.src = Some((name.into(), text.into()));
        self.span = Some((start, len));
        self
    }
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "rift": 1,
            "kind": "error",
            "code": self.code.as_str(),
            "message": self.message,
            "help": self.help,
            "at": self.at,
        })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for Error {}

impl miette::Diagnostic for Error {
    fn code<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        Some(Box::new(format!("rift::{}", self.code.as_str())))
    }
    fn help<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        match (&self.help, &self.at) {
            (Some(h), Some(a)) => Some(Box::new(format!("{h}\nin {a}"))),
            (Some(h), None) => Some(Box::new(h.clone())),
            (None, Some(a)) => Some(Box::new(format!("in {a}"))),
            (None, None) => None,
        }
    }
    fn severity(&self) -> Option<miette::Severity> {
        Some(miette::Severity::Error)
    }
    fn source_code(&self) -> Option<&dyn miette::SourceCode> {
        self.src.as_ref().map(|(_, text)| text as &dyn miette::SourceCode)
    }
    fn labels(&self) -> Option<Box<dyn Iterator<Item = miette::LabeledSpan> + '_>> {
        let (start, len) = self.span?;
        let label = miette::LabeledSpan::new(Some("here".to_string()), start, len);
        Some(Box::new(std::iter::once(label)))
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn io(what: &str, e: std::io::Error) -> Error {
    Error::new(Code::Io, format!("{what}: {e}"))
}
