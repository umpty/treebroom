//! Running git, always in the same surroundings.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;

use crate::error::{Error, Result};

/// The oldest git that is supported.
const OLDEST: (u32, u32) = (2, 31);

/// Settings that could hide a change, run a program or leave out commits.
const SETTINGS: [&str; 14] = [
    "core.fsmonitor=false",
    "core.untrackedCache=false",
    "core.hooksPath=/dev/null",
    "core.trustctime=true",
    "core.checkStat=default",
    "core.quotePath=false",
    "color.ui=false",
    "gc.auto=0",
    "maintenance.auto=false",
    "log.showRoot=true",
    "log.showSignature=false",
    "status.renames=false",
    "merge.conflictStyle=merge",
    "advice.statusHints=false",
];

/// Variables of git that choose the configuration, and stay.
const KEPT: [&str; 6] = [
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_COUNT",
    "GIT_EXEC_PATH",
    "GIT_TEMPLATE_DIR",
];

/// Where a command of git looks.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Place<'a> {
    /// Let git find the repository from this directory.
    Directory(&'a Path),
    /// The repository itself, without files.
    Repository(&'a Path),
    /// The files of one worktree, wherever its two halves are now.
    Worktree {
        admin: &'a Path,
        common: &'a Path,
        files: &'a Path,
    },
}

/// One command of git that is being put together.
#[derive(Debug)]
pub(crate) struct Git {
    command: Command,
    name: String,
    input: Option<Vec<u8>>,
}

impl Git {
    pub(crate) fn new(place: Place, name: &str) -> Self {
        let mut command = Command::new(program());
        for (variable, _) in std::env::vars_os() {
            let bytes = variable.as_bytes();
            let kept = KEPT.iter().any(|kept| variable == *kept)
                || bytes.starts_with(b"GIT_CONFIG_KEY_")
                || bytes.starts_with(b"GIT_CONFIG_VALUE_");
            if bytes.starts_with(b"GIT_") && !kept {
                command.env_remove(variable);
            }
        }
        command
            .env("LC_ALL", "C")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            // A partial clone would fetch what it lacks.
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "none")
            .env("GIT_LITERAL_PATHSPECS", "1");
        match place {
            Place::Directory(directory) => {
                command.current_dir(directory);
            }
            Place::Repository(common) => {
                command.current_dir(common).env("GIT_DIR", common);
            }
            Place::Worktree {
                admin,
                common,
                files,
            } => {
                command
                    .current_dir(files)
                    .env("GIT_DIR", admin)
                    .env("GIT_COMMON_DIR", common)
                    .env("GIT_WORK_TREE", files);
            }
        }
        for setting in SETTINGS {
            command.args(["-c", setting]);
        }
        command.arg(name).process_group(0);
        Self {
            command,
            name: name.to_owned(),
            input: None,
        }
    }

    pub(crate) fn args(mut self, arguments: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        self.command.args(arguments);
        self
    }

    pub(crate) fn env(mut self, name: &str, value: impl AsRef<OsStr>) -> Self {
        self.command.env(name, value);
        self
    }

    pub(crate) fn input(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.input = Some(input.into());
        self
    }

    /// Runs it and gives whatever came out, also of a failure.
    pub(crate) fn output(mut self) -> Result<Output> {
        self.command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let Some(input) = self.input else {
            self.command.stdin(Stdio::null());
            return self.command.output().map_err(Error::NoGit);
        };
        let mut child = self
            .command
            .stdin(Stdio::piped())
            .spawn()
            .map_err(Error::NoGit)?;
        let stdin = child.stdin.take();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                if let Some(mut stdin) = stdin {
                    // A command that fails stops reading, and then says why.
                    _ = stdin.write_all(&input);
                }
            });
            child.wait_with_output().map_err(Error::NoGit)
        })
    }

    /// Runs it and gives what it wrote. Anything but success is an error.
    pub(crate) fn run(self) -> Result<Vec<u8>> {
        let name = self.name.clone();
        let output = self.output()?;
        if !output.status.success() {
            return Err(Error::git(&name, &output.stderr, output.status));
        }
        Ok(output.stdout)
    }

    /// Runs it and also refuses success with a complaint: git warns about a
    /// directory it cannot read and goes on as if it were empty.
    pub(crate) fn run_without_complaint(self) -> Result<Vec<u8>> {
        let name = self.name.clone();
        let output = self.output()?;
        if !output.status.success() || !output.stderr.is_empty() {
            return Err(Error::git(&name, &output.stderr, output.status));
        }
        Ok(output.stdout)
    }

    /// Runs it for a yes or a no: exit code 0 or 1.
    pub(crate) fn ask(self) -> Result<bool> {
        let name = self.name.clone();
        let output = self.output()?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(Error::git(&name, &output.stderr, output.status)),
        }
    }
}

/// The program itself. On macOS `git` is a small one that searches for the real
/// one each time, which takes longer than most commands.
fn program() -> &'static Path {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    PROGRAM.get_or_init(|| {
        let output = Command::new("git").arg("--exec-path").output();
        let folder = output
            .map(|output| path(&output.stdout))
            .unwrap_or_default();
        let real = folder.join("git");
        if folder.is_absolute() && real.is_file() {
            real
        } else {
            PathBuf::from("git")
        }
    })
}

/// Runs a command in the repository and gives what it wrote.
pub(crate) fn run(
    place: Place,
    name: &str,
    arguments: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Result<Vec<u8>> {
    Git::new(place, name).args(arguments).run()
}

/// The parts of an answer that ends every part with a zero byte.
pub(crate) fn parts(answer: &[u8]) -> impl Iterator<Item = &[u8]> {
    let end = answer.strip_suffix(b"\0").unwrap_or(answer);
    let empty = answer.is_empty();
    end.split(|byte| *byte == 0).filter(move |_| !empty)
}

/// The lines of an answer.
pub(crate) fn lines(answer: &[u8]) -> impl Iterator<Item = &[u8]> {
    answer
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
}

/// An answer of one line that is a path.
pub(crate) fn path(answer: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(
        answer.strip_suffix(b"\n").unwrap_or(answer),
    ))
}

/// Refuses a git that is missing or too old.
pub(crate) fn check_version() -> Result<()> {
    let output = Command::new("git")
        .arg("version")
        .output()
        .map_err(Error::NoGit)?;
    let text = String::from_utf8_lossy(&output.stdout);
    let found = text.trim().trim_start_matches("git version ");
    let mut numbers = found.split(['.', ' ']).map(str::parse::<u32>);
    match (numbers.next(), numbers.next()) {
        (Some(Ok(major)), Some(Ok(minor))) if (major, minor) >= OLDEST => Ok(()),
        _ => Err(Error::OldGit {
            found: crate::text::one_line(found),
        }),
    }
}

/// The name of an object: a commit, a tree or the content of a file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Oid(String);

impl Oid {
    pub(crate) fn parse(text: &[u8]) -> Option<Self> {
        const LENGTHS: [usize; 2] = [40, 64];
        let hex = |byte: &u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte);
        (LENGTHS.contains(&text.len()) && text.iter().all(hex))
            .then(|| Self(String::from_utf8_lossy(text).into_owned()))
    }

    /// The first object name in the answer of a command.
    pub(crate) fn from_answer(command: &str, answer: &[u8]) -> Result<Self> {
        lines(answer)
            .next()
            .and_then(Self::parse)
            .ok_or_else(|| Error::Answer {
                command: command.to_owned(),
            })
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn short(&self) -> &str {
        &self.0[..9]
    }

    /// The name git gives to nothing, as in the first entry of a reflog.
    pub(crate) fn is_null(&self) -> bool {
        self.0.bytes().all(|byte| byte == b'0')
    }
}

impl AsRef<OsStr> for Oid {
    fn as_ref(&self) -> &OsStr {
        self.0.as_ref()
    }
}

/// The input of a command that reads one object name per line.
pub(crate) fn listed<'a>(names: impl IntoIterator<Item = &'a Oid>) -> String {
    names.into_iter().fold(String::new(), |mut list, name| {
        list.push_str(name.as_str());
        list.push('\n');
        list
    })
}

/// The commit of a branch, or nothing when there is no such branch.
pub(crate) fn branch_commit(common: &Path, name: &OsStr) -> Result<Option<Oid>> {
    let output = Git::new(Place::Repository(common), "rev-parse")
        .args(["--verify", "--quiet", "--end-of-options"])
        .args([joined("refs/heads/", name)])
        .output()?;
    Ok(Oid::from_answer("rev-parse", &output.stdout).ok())
}

/// An argument made of a text and the bytes of a name.
pub(crate) fn joined(start: &str, end: &OsStr) -> OsString {
    let mut argument = OsString::from(start);
    argument.push(end);
    argument
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_answers() {
        assert_eq!(parts(b"a\0b\0").collect::<Vec<_>>(), [b"a", b"b"]);
        assert_eq!(parts(b"").count(), 0);
        assert_eq!(parts(b"a\0\0").count(), 2);
        assert_eq!(lines(b"a\n\nb\n").count(), 2);
        assert_eq!(path(b"/a \n"), Path::new("/a "));
    }

    #[test]
    fn an_object_name_is_hex_of_the_right_length() {
        assert!(Oid::parse(&[b'a'; 40]).is_some());
        assert!(Oid::parse(&[b'a'; 64]).is_some());
        assert!(Oid::parse(&[b'a'; 41]).is_none());
        assert!(Oid::parse(&[b'g'; 40]).is_none());
        assert!(Oid::parse(b"--output=x").is_none());
        assert!(Oid::parse(&[b'0'; 40]).is_some_and(|oid| oid.is_null()));
    }
}
