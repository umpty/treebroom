//! Showing what was found, to people and to programs.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::archive::Kept;
use crate::repository::Repository;
use crate::survey::Surveyed;
use crate::text::{age, count, quote, short, size};
use crate::verdict::{Item, Removal, Status};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Colour {
    Yes,
    No,
}

/// Writes text for people, with paths as seen from one directory.
#[derive(Debug)]
pub(crate) struct Text<W> {
    pub(crate) out: W,
    pub(crate) here: PathBuf,
    pub(crate) colour: Colour,
}

impl<W: Write> Text<W> {
    /// One repository and everything in it.
    pub(crate) fn repository(&mut self, surveyed: &Surveyed, now: u64) -> io::Result<()> {
        let repository = &surveyed.repository;
        let worktrees = repository.worktrees.len() as u64;
        let branches = repository.branches.len() as u64;
        let mut title = format!(
            "{}  {}, {}",
            short(repository.directory(), &self.here),
            count(worktrees, "worktree"),
            count(branches, "branch")
        );
        if let Some(time) = repository.fetched.filter(|_| repository.has_remote()) {
            _ = write!(title, ", fetched {} ago", age(now.saturating_sub(time)));
        }
        writeln!(self.out, "{}", self.bold(&title))?;
        self.rows(&surveyed.items, |item| item.reasons.clone())?;
        if !surveyed.kept.is_empty() {
            let bytes = surveyed.kept.iter().map(|kept| kept.record.bytes).sum();
            let number = count(surveyed.kept.len() as u64, "item");
            writeln!(self.out, "  {number} of {} kept for undo", size(bytes))?;
        }
        Ok(())
    }

    /// A worktree that no repository knows.
    pub(crate) fn broken(&mut self, path: &Path, reason: &str) -> io::Result<()> {
        let status = self.status(Status::Broken);
        writeln!(
            self.out,
            "  {status}  {}  {reason}",
            short(path, &self.here)
        )
    }

    fn row<'a>(&self, item: &'a Item) -> ([String; 2], &'a Item) {
        ([self.title(item), item.bytes.map_or_default(size)], item)
    }

    /// The name of an item, as it is shown everywhere.
    pub(crate) fn title(&self, item: &Item) -> String {
        let name = item.branch.as_deref().map(quote);
        match (&item.path, name) {
            (Some(path), Some(name)) => format!("{} [{name}]", short(path, &self.here)),
            (Some(path), None) => format!("{} [detached]", short(path, &self.here)),
            (None, name) => format!("branch {}", name.unwrap_or_default()),
        }
    }

    /// The old copies that would be deleted for good.
    pub(crate) fn expired(&mut self, kept: &[Kept], now: u64) -> io::Result<()> {
        for kept in kept {
            writeln!(
                self.out,
                "deleted for good: {}, removed {} ago, {}",
                crate::clean::title(kept, &self.here),
                age(now.saturating_sub(kept.record.time)),
                size(kept.record.bytes)
            )?;
        }
        Ok(())
    }

    /// What would be removed from one repository.
    pub(crate) fn plan(&mut self, surveyed: &Surveyed) -> io::Result<()> {
        let title = self.bold(&short(surveyed.repository.directory(), &self.here));
        writeln!(self.out, "{title}")?;
        self.rows(&surveyed.items, |item| {
            let mut lines = item.reasons.clone();
            if item.removal == Removal::Worktree && item.branch.is_some() {
                lines.push("the branch stays".to_owned());
            }
            let mut large = item
                .builds
                .iter()
                .filter(|build| !build.is_small)
                .peekable();
            if large.peek().is_some() {
                let builds =
                    large.map(|build| format!("{} {}", quote(&build.path), size(build.bytes)));
                let builds: Vec<String> = builds.collect();
                lines.push(format!("deleted at once: {}", builds.join(", ")));
            }
            lines
        })
    }

    fn rows(&mut self, items: &[Item], lines: impl Fn(&Item) -> Vec<String>) -> io::Result<()> {
        let rows: Vec<_> = items.iter().map(|item| self.row(item)).collect();
        let width = |column: usize| {
            rows.iter()
                .map(|(cells, _)| cells[column].chars().count())
                .max()
        };
        let widths = [width(0), width(1)].map(Option::unwrap_or_default);
        for (cells, item) in &rows {
            let status = self.status(item.status);
            let path = pad(&cells[0], widths[0]);
            let cost = pad_left(&cells[1], widths[1]);
            let lines = lines(item);
            let mut lines = lines.iter();
            let first = lines.next().map_or("", String::as_str);
            writeln!(self.out, "  {status}  {path}  {cost}  {first}")?;
            for line in lines {
                let indent = 2 + 9 + 2 + widths[0] + 2 + widths[1] + 2;
                writeln!(self.out, "{:indent$}{line}", "")?;
            }
        }
        Ok(())
    }

    fn status(&self, status: Status) -> String {
        const WIDEST: usize = 9;
        let colour = match status {
            Status::Done => "32",
            Status::Forgotten => "36",
            Status::Keep => "0",
            Status::Unsure => "33",
            Status::Broken => "31",
        };
        self.paint(&pad(status.name(), WIDEST), colour)
    }

    pub(crate) fn bold(&self, text: &str) -> String {
        self.paint(text, "1")
    }

    fn paint(&self, text: &str, code: &str) -> String {
        match self.colour {
            Colour::Yes => format!("\x1b[{code}m{text}\x1b[0m"),
            Colour::No => text.to_owned(),
        }
    }
}

fn pad(text: &str, width: usize) -> String {
    let missing = width.saturating_sub(text.chars().count());
    format!("{text}{}", " ".repeat(missing))
}

fn pad_left(text: &str, width: usize) -> String {
    let missing = width.saturating_sub(text.chars().count());
    format!("{}{text}", " ".repeat(missing))
}

/// A path or name for programs: as text, and as its exact bytes when it is not
/// text.
#[derive(Debug, Serialize)]
pub(crate) struct Name {
    text: String,
    hex: Option<String>,
}

impl Name {
    fn new(name: impl AsRef<OsStr>) -> Self {
        let bytes = name.as_ref().as_bytes();
        Self {
            text: String::from_utf8_lossy(bytes).into_owned(),
            hex: std::str::from_utf8(bytes).is_err().then(|| hex(bytes)),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        _ = write!(text, "{byte:02x}");
        text
    })
}

/// What was done to an item.
#[derive(Debug, Serialize)]
pub(crate) struct Step<'a> {
    pub(crate) action: &'a str,
    pub(crate) run: Option<&'a str>,
    pub(crate) freed: Option<u64>,
}

/// One line of JSON.
#[derive(Debug, Serialize)]
struct Line<'a> {
    #[serde(flatten)]
    step: Option<&'a Step<'a>>,
    kind: &'a str,
    repository: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    repository_hex: Option<String>,
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_hex: Option<String>,
    branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch_hex: Option<String>,
    commit: Option<&'a str>,
    status: &'a str,
    reasons: &'a [String],
    removes_worktree: bool,
    removes_branch: bool,
    bytes: Option<u64>,
    build_directories: Vec<BuildLine>,
    last_used: Option<u64>,
}

#[derive(Debug, Serialize)]
struct BuildLine {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_hex: Option<String>,
    bytes: u64,
    kept_for_undo: bool,
}

/// Writes one worktree or branch as a line of JSON.
pub(crate) fn json(
    out: &mut impl Write,
    step: Option<&Step>,
    repository: &Repository,
    item: &Item,
) -> io::Result<()> {
    let split = |name: Option<Name>| name.map_or((None, None), |name| (Some(name.text), name.hex));
    let directory = Name::new(repository.directory());
    let (path, path_hex) = split(item.path.as_ref().map(Name::new));
    let (branch, branch_hex) = split(item.branch.as_ref().map(Name::new));
    let builds = item.builds.iter().map(|build| {
        let path = Name::new(&build.path);
        BuildLine {
            path: path.text,
            path_hex: path.hex,
            bytes: build.bytes,
            kept_for_undo: build.is_small,
        }
    });
    let line = Line {
        step,
        kind: if item.path.is_some() {
            "worktree"
        } else {
            "branch"
        },
        repository: directory.text,
        repository_hex: directory.hex,
        path,
        path_hex,
        branch,
        branch_hex,
        commit: item.commit.as_ref().map(crate::git::Oid::as_str),
        status: item.status.name(),
        reasons: &item.reasons,
        removes_worktree: matches!(item.removal, Removal::Worktree | Removal::WorktreeAndBranch),
        removes_branch: matches!(item.removal, Removal::Branch | Removal::WorktreeAndBranch),
        bytes: item.bytes,
        build_directories: builds.collect(),
        last_used: Some(item.used).filter(|time| *time > 0),
    };
    write_line(out, &line)
}

/// Writes something that is kept for undo.
pub(crate) fn json_kept(
    out: &mut impl Write,
    kept: &Kept,
    action: &str,
    message: Option<&str>,
) -> io::Result<()> {
    let record = &kept.record;
    let path = record
        .worktree
        .as_ref()
        .map(|worktree| Name::new(worktree.path.name()));
    let branch = record
        .branch
        .as_ref()
        .map(|branch| Name::new(branch.name.name()));
    let repository = Name::new(&kept.common);
    write_line(
        out,
        &serde_json::json!({
            "action": action,
            "run": kept.run,
            "repository": repository.text,
            "repository_hex": repository.hex,
            "path": path.as_ref().map(|name| &name.text),
            "path_hex": path.as_ref().and_then(|name| name.hex.as_ref()),
            "branch": branch.as_ref().map(|name| &name.text),
            "branch_hex": branch.as_ref().and_then(|name| name.hex.as_ref()),
            "bytes": record.bytes,
            "message": message,
        }),
    )
}

/// Writes a broken worktree that belongs to no repository.
pub(crate) fn json_broken(out: &mut impl Write, path: &Path, reason: &str) -> io::Result<()> {
    let name = Name::new(path);
    write_line(
        out,
        &serde_json::json!({
            "kind": "worktree",
            "repository": null,
            "path": name.text,
            "path_hex": name.hex,
            "status": Status::Broken.name(),
            "reasons": [reason],
            "removes_worktree": false,
            "removes_branch": false,
        }),
    )
}

pub(crate) fn write_line(out: &mut impl Write, line: &impl Serialize) -> io::Result<()> {
    let mut text = serde_json::to_vec(line)?;
    text.push(b'\n');
    out.write_all(&text)
}
