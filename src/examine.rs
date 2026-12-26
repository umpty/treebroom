//! Looking for work in a worktree that exists nowhere else.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufReader, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use crate::build;
use crate::discover;
use crate::error::{Error, Result};
use crate::git::{self, Git, Oid, Place, parts};
use crate::measure::{self, Sizes, Space, walk};
use crate::reflog;
use crate::repository::{Head, fits, head, modified};
use crate::text::{count, quote};

/// The two halves of a worktree. They can lie somewhere else than git knows,
/// and are examined there as well.
#[derive(Debug, Clone)]
pub(crate) struct Halves {
    pub(crate) files: PathBuf,
    pub(crate) admin: PathBuf,
    /// Where they were when git last wrote paths into them.
    pub(crate) home_files: PathBuf,
    pub(crate) home_admin: PathBuf,
}

/// What the examination needs to know about the repository.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Around<'a> {
    pub(crate) common: &'a Path,
    pub(crate) main: Option<&'a Path>,
    pub(crate) disposable: &'a [String],
    pub(crate) large_files: &'a Path,
    pub(crate) tables: bool,
    /// Whether attributes are set outside the files of a worktree.
    pub(crate) has_attributes: bool,
    pub(crate) sizes: Sizes,
}

/// Why a worktree has to stay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reason {
    Changed(Paths),
    Staged(Paths),
    Untracked(Paths),
    Ignored(Paths),
    Hidden(Paths),
    InProgress(&'static str),
    OwnRepository(Paths),
    Submodule {
        path: PathBuf,
        why: String,
    },
    LargeFiles(Paths),
    Mounted(Paths),
    /// Files that a filter changes on the way into git.
    Filtered(Paths),
    /// References that only it has and that lead to no commit.
    OwnReference(Paths),
    /// Directories of another user, which could not be deleted.
    Foreign(Paths),
    Unreadable(String),
}

/// How many files, and the first of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Paths(pub(crate) Vec<PathBuf>);

impl std::fmt::Display for Paths {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const SHOWN: usize = 2;
        let shown: Vec<String> = self.0.iter().take(SHOWN).map(quote).collect();
        formatter.write_str(&shown.join(", "))?;
        match self.0.len().saturating_sub(SHOWN) {
            0 => Ok(()),
            more => write!(formatter, " and {more} more"),
        }
    }
}

impl Reason {
    /// Whether nothing was found that would be a reason.
    fn is_empty(&self) -> bool {
        match self {
            Self::Changed(paths)
            | Self::Staged(paths)
            | Self::Untracked(paths)
            | Self::Ignored(paths)
            | Self::Hidden(paths)
            | Self::OwnRepository(paths)
            | Self::LargeFiles(paths)
            | Self::Mounted(paths)
            | Self::Filtered(paths)
            | Self::OwnReference(paths)
            | Self::Foreign(paths) => paths.0.is_empty(),
            Self::InProgress(_) | Self::Submodule { .. } | Self::Unreadable(_) => false,
        }
    }
}

impl std::fmt::Display for Reason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let files = |paths: &Paths| count(paths.0.len() as u64, "file");
        match self {
            Self::Changed(paths) => write!(formatter, "{} changed: {paths}", files(paths)),
            Self::Staged(paths) => write!(formatter, "{} staged: {paths}", files(paths)),
            Self::Untracked(paths) => write!(formatter, "{} not in git: {paths}", files(paths)),
            Self::Ignored(paths) => {
                write!(
                    formatter,
                    "{} ignored by git and only here: {paths}",
                    files(paths)
                )
            }
            Self::Hidden(paths) => {
                write!(
                    formatter,
                    "{} changed that git was told to skip: {paths}",
                    files(paths)
                )
            }
            Self::InProgress(what) => write!(formatter, "{what} in progress"),
            Self::OwnRepository(paths) => {
                write!(formatter, "holds another repository: {paths}")
            }
            Self::Submodule { path, why } => write!(formatter, "submodule {}: {why}", quote(path)),
            Self::LargeFiles(paths) => {
                write!(formatter, "{} of LFS only here: {paths}", files(paths))
            }
            Self::Mounted(paths) => write!(formatter, "something is mounted at {paths}"),
            Self::Filtered(paths) => write!(
                formatter,
                "{} with content that a filter keeps out of git: {paths}",
                files(paths)
            ),
            Self::OwnReference(paths) => {
                write!(formatter, "references that only it has: {paths}")
            }
            Self::Foreign(paths) => {
                write!(formatter, "directories of another user in it: {paths}")
            }
            Self::Unreadable(message) => write!(formatter, "cannot be examined: {message}"),
        }
    }
}

/// Build directories up to this size are kept for undo. The space is not worth
/// what somebody may have put into them.
const LARGEST_KEPT: u64 = 16 * 1024 * 1024;

/// A directory that a build makes again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Build {
    pub(crate) path: PathBuf,
    pub(crate) bytes: u64,
    /// Whether it is so small that it is kept for undo like everything else.
    pub(crate) is_small: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Findings {
    pub(crate) reasons: Vec<Reason>,
    pub(crate) builds: Vec<Build>,
    /// Space that comes free when all of it goes.
    pub(crate) bytes: u64,
    pub(crate) head: Option<Head>,
    /// Commits that a detached head was on when it went elsewhere, and those of
    /// references that only this worktree has.
    pub(crate) left_behind: Vec<Oid>,
    /// Every commit it was on, as far as git remembers.
    pub(crate) visited: Vec<Oid>,
    /// When something last happened in it.
    pub(crate) used: u64,
}

/// Whether the files of a worktree are there to be examined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Files {
    There,
    Gone,
}

/// Examines a worktree. What goes wrong on the way is a reason to keep it.
pub(crate) fn examine(halves: &Halves, files: Files, around: Around) -> Findings {
    let mut examination = Examination {
        around,
        findings: Findings::default(),
        space: Space::default(),
    };
    let result = match files {
        Files::There => examination.worktree(halves),
        Files::Gone => examination.remains(halves),
    };
    if let Err(error) = result {
        let reason = Reason::Unreadable(error.to_string());
        examination.findings.reasons.push(reason);
    }
    examination.findings.bytes = examination.space.freed();
    examination.findings
}

struct Examination<'a> {
    around: Around<'a>,
    findings: Findings,
    space: Space,
}

/// The files of a worktree or of a submodule in it.
struct Tree<'a> {
    place: Place<'a>,
    files: &'a Path,
    /// Where it lies in the worktree. Empty for the worktree itself.
    inside: &'a Path,
}

#[derive(Default)]
struct Status {
    changed: Vec<PathBuf>,
    untracked: Vec<PathBuf>,
    ignored: Vec<PathBuf>,
}

impl Examination<'_> {
    fn found(&mut self, reason: impl FnOnce(Paths) -> Reason, paths: Vec<PathBuf>) {
        let reason = reason(Paths(paths));
        // A walk can come across a mount that the system named before.
        if !(reason.is_empty() || self.findings.reasons.contains(&reason)) {
            self.findings.reasons.push(reason);
        }
    }

    fn worktree(&mut self, halves: &Halves) -> Result<()> {
        let common = self.around.common;
        self.findings.head = Some(head(common, &halves.admin)?);
        self.findings.used = last_use(&halves.admin);
        self.findings
            .reasons
            .extend(in_progress(&halves.admin).map(Reason::InProgress));
        self.history(halves)?;
        let mounts = measure::mounts_below(&halves.files);
        self.found(Reason::Mounted, sorted(relative(mounts, &halves.files)));
        let place = Place::Worktree {
            admin: &halves.admin,
            common,
            files: &halves.files,
        };
        self.tree(
            &Tree {
                place,
                files: &halves.files,
                inside: Path::new(""),
            },
            halves,
        )?;
        self.modules(&halves.admin.join("modules"))?;
        let admin = walk(&halves.admin, self.around.sizes, &HashSet::new())?;
        self.space.merge(&admin.space);
        Ok(())
    }

    /// Reads where the HEAD of the worktree has been.
    fn history(&mut self, halves: &Halves) -> Result<()> {
        let log = if self.around.tables {
            let place = Place::Worktree {
                admin: &halves.admin,
                common: self.around.common,
                files: &halves.admin,
            };
            reflog::ask(place, OsStr::new("HEAD"))?
        } else {
            reflog::read(&halves.admin.join("logs/HEAD"))?
        };
        let mut left: Vec<Oid> = log.iter().filter_map(reflog::Entry::left_behind).collect();
        left.extend(self.own_references(halves)?);
        left.sort();
        left.dedup();
        self.findings.left_behind = left;
        let visited = log
            .into_iter()
            .flat_map(|entry| entry.old.into_iter().chain([entry.new]));
        let mut visited: Vec<Oid> = visited.filter(|oid| !oid.is_null()).collect();
        visited.sort();
        visited.dedup();
        // It may lead to what a reset left, when there is no log.
        let before = fs::read(halves.admin.join("ORIG_HEAD")).unwrap_or_default();
        visited.extend(Oid::parse(before.trim_ascii()));
        self.findings.visited = visited;
        Ok(())
    }

    /// The commits of references that only this worktree has. A reference to
    /// something else, such as a tag with a message, is a reason to stay.
    fn own_references(&mut self, halves: &Halves) -> Result<Vec<Oid>> {
        if !self.around.tables && !halves.admin.join("refs/worktree").exists() {
            return Ok(Vec::new());
        }
        let place = Place::Worktree {
            admin: &halves.admin,
            common: self.around.common,
            files: &halves.admin,
        };
        let form = "--format=%(objecttype) %(objectname) %(refname)";
        let answer = git::run(place, "for-each-ref", [form, "refs/worktree"])?;
        let mut commits = Vec::new();
        let mut others = Vec::new();
        for line in git::lines(&answer) {
            let mut fields = line.splitn(3, |byte| *byte == b' ');
            let (kind, oid, name) = (fields.next(), fields.next(), fields.next());
            match (kind, oid.and_then(Oid::parse)) {
                (Some(b"commit"), Some(oid)) => commits.push(oid),
                _ => others.push(PathBuf::from(OsStr::from_bytes(name.unwrap_or(line)))),
            }
        }
        self.found(Reason::OwnReference, others);
        Ok(commits)
    }

    /// Examines what git still has of a worktree whose files are gone.
    fn remains(&mut self, halves: &Halves) -> Result<()> {
        let common = self.around.common;
        self.findings.head = Some(head(common, &halves.admin)?);
        self.findings.used = last_use(&halves.admin);
        self.findings
            .reasons
            .extend(in_progress(&halves.admin).map(Reason::InProgress));
        self.history(halves)?;
        if halves.admin.join("index").exists() {
            let place = Place::Worktree {
                admin: &halves.admin,
                common,
                files: &halves.admin,
            };
            self.found(Reason::Staged, staged(place)?);
        }
        self.modules(&halves.admin.join("modules"))?;
        let admin = walk(&halves.admin, self.around.sizes, &HashSet::new())?;
        self.space.merge(&admin.space);
        Ok(())
    }

    fn tree(&mut self, tree: &Tree, halves: &Halves) -> Result<()> {
        let index = index(tree.place)?;
        let links = || index.iter().filter(|entry| entry.is_link);
        let is_checked_out = |entry: &&Indexed| exists(&tree.files.join(&entry.path).join(".git"));
        let mut status = status(tree, links().any(|entry| is_checked_out(&entry)))?;
        for entry in links().filter(|entry| !is_checked_out(entry)) {
            // Git says nothing about files where a submodule could be.
            let folder = tree.files.join(&entry.path);
            if fs::read_dir(&folder).is_ok_and(|mut entries| entries.next().is_some()) {
                status.untracked.push(entry.path.clone());
            }
        }
        self.found(Reason::Changed, tree.within(&status.changed));
        self.found(Reason::Untracked, tree.within(&status.untracked));
        self.found(Reason::Hidden, tree.within(&hidden_changes(tree, &index)?));
        if self.has_attributes(&index) {
            let (large, filtered) = with_filters(tree)?;
            let large = self.large_files(tree, large)?;
            self.found(Reason::LargeFiles, tree.within(&large));
            self.found(Reason::Filtered, tree.within(&filtered));
        }

        let mut submodules = Vec::new();
        for entry in links().filter(is_checked_out) {
            self.submodule(tree, entry, halves)?;
            submodules.push(tree.files.join(&entry.path));
        }
        let ignored = status.ignored.iter().map(|path| tree.files.join(path));
        let ignored: HashSet<PathBuf> = ignored.collect();
        if tree.inside.as_os_str().is_empty() {
            let walk = walk(tree.files, self.around.sizes, &ignored)?;
            self.space.merge(&walk.space);
            self.found(Reason::Mounted, relative(walk.mounts, tree.files));
            self.found(Reason::Foreign, relative(walk.foreign, tree.files));
            let own = walk.repositories.into_iter().filter(|path| {
                !submodules
                    .iter()
                    .any(|submodule| path.starts_with(submodule))
            });
            let own = relative(own.collect(), tree.files);
            let unknown = own.into_iter().filter(|path| {
                // The status names an untracked repository already.
                !status
                    .untracked
                    .iter()
                    .any(|untracked| path.starts_with(untracked))
            });
            self.found(Reason::OwnRepository, unknown.collect());
        }
        self.ignored(tree, &ignored)
    }

    /// Looks at what git ignores: what a build makes again may go, and so may
    /// what the first worktree has as well. Anything else is only here.
    fn ignored(&mut self, tree: &Tree, ignored: &HashSet<PathBuf>) -> Result<()> {
        let mut only_here = Vec::new();
        let mut repositories = Vec::new();
        let mut waiting: Vec<PathBuf> = ignored.iter().cloned().collect();
        let mut space = Space::default();
        let mut foreign = Vec::new();
        while let Some(path) = waiting.pop() {
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(Error::file(path)(error)),
            };
            if !metadata.is_dir() {
                space.add(&metadata);
                if !self.is_expendable(tree, &path, &metadata)? {
                    only_here.push(path);
                }
                continue;
            }
            if path.join(".git").exists() {
                space.merge(&walk(&path, self.around.sizes, &HashSet::new())?.space);
                repositories.push(path);
                continue;
            }
            let expected = build::recognize(&path);
            if let Some(expected) = expected {
                let walk = walk(&path, self.around.sizes, &HashSet::new())?;
                space.merge(&walk.space);
                repositories.extend(walk.repositories);
                self.found(Reason::Mounted, relative(walk.mounts, tree.files));
                foreign.extend(walk.foreign);
                self.findings.builds.push(Build {
                    path: tree
                        .inside
                        .join(path.strip_prefix(tree.files).unwrap_or(&path)),
                    bytes: walk.space.freed(),
                    is_small: measure::is_at_most(&path, LARGEST_KEPT)?,
                });
                let strangers = expected.strangers(&path).map_err(Error::file(&path))?;
                self.judge_strangers(tree, strangers, &mut only_here)?;
                continue;
            }
            space.add(&metadata);
            if measure::is_foreign(&metadata) {
                foreign.push(path);
                continue;
            }
            for entry in fs::read_dir(&path).map_err(Error::file(&path))? {
                waiting.push(entry.map_err(Error::file(&path))?.path());
            }
        }
        // The walk of the worktree went through its submodules already.
        if tree.inside.as_os_str().is_empty() {
            self.space.merge(&space);
        }
        let relative_here = relative(only_here, tree.files);
        self.found(Reason::Ignored, tree.within(&sorted(relative_here)));
        let foreign = sorted(relative(foreign, tree.files));
        self.found(Reason::Foreign, tree.within(&foreign));
        let repositories = relative(repositories, tree.files);
        self.found(Reason::OwnRepository, tree.within(&sorted(repositories)));
        self.findings
            .builds
            .sort_by(|one, other| one.path.cmp(&other.path));
        Ok(())
    }

    /// Looks at every file that a build did not make in its directory.
    fn judge_strangers(
        &self,
        tree: &Tree,
        mut waiting: Vec<PathBuf>,
        only_here: &mut Vec<PathBuf>,
    ) -> Result<()> {
        while let Some(path) = waiting.pop() {
            let metadata = fs::symlink_metadata(&path).map_err(Error::file(&path))?;
            if metadata.is_dir() {
                for entry in fs::read_dir(&path).map_err(Error::file(&path))? {
                    waiting.push(entry.map_err(Error::file(&path))?.path());
                }
            } else if !self.is_expendable(tree, &path, &metadata)? {
                only_here.push(path);
            }
        }
        Ok(())
    }

    fn is_expendable(&self, tree: &Tree, path: &Path, metadata: &fs::Metadata) -> Result<bool> {
        const LEFT_BY_SYSTEMS: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];
        let name = path.file_name().unwrap_or_default();
        if !metadata.is_file()
            || metadata.len() == 0
            || LEFT_BY_SYSTEMS.iter().any(|known| name == *known)
            || path.extension().is_some_and(|extension| extension == "pyc")
        {
            return Ok(true);
        }
        let inside = path.strip_prefix(tree.files).unwrap_or(path);
        let inside = tree.inside.join(inside);
        let named = |path: &Path| {
            let whole = path.as_os_str();
            let last = path.file_name().unwrap_or_default();
            self.around
                .disposable
                .iter()
                .any(|pattern| fits(pattern, whole) || fits(pattern, last))
        };
        if inside
            .ancestors()
            .filter(|path| !path.as_os_str().is_empty())
            .any(named)
        {
            return Ok(true);
        }
        match self.around.main {
            Some(main) => is_same(path, metadata, &main.join(inside)),
            None => Ok(false),
        }
    }

    /// Whether anything can say which files are large. Most repositories have
    /// nothing of the kind, and git need not be asked.
    fn has_attributes(&self, index: &[Indexed]) -> bool {
        let is_one = |entry: &Indexed| entry.path.as_os_str().as_bytes().ends_with(ATTRIBUTES);
        self.around.has_attributes || index.iter().any(is_one)
    }

    /// Files whose content git only has a pointer to. The content is safe when
    /// the repository, which stays, holds it.
    fn large_files(&self, tree: &Tree, large: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
        let mut only_here = Vec::new();
        for path in large {
            let Some(on_disk) = beginning(&tree.files.join(&path))? else {
                continue;
            };
            if on_disk.starts_with(POINTER) {
                continue;
            }
            let object = git::joined(":", path.as_os_str());
            let pointer = Git::new(tree.place, "cat-file")
                .args(["blob"])
                .args([object])
                .run()?;
            let stored = pointer_target(&pointer).is_some_and(|(oid, size)| {
                let folder = self
                    .around
                    .large_files
                    .join("objects")
                    .join(&oid[..2])
                    .join(&oid[2..4]);
                fs::metadata(folder.join(&oid)).is_ok_and(|file| file.len() == size)
            });
            if !stored {
                only_here.push(path);
            }
        }
        Ok(only_here)
    }

    fn submodule(&mut self, tree: &Tree, entry: &Indexed, halves: &Halves) -> Result<()> {
        let files = tree.files.join(&entry.path);
        let inside = tree.inside.join(&entry.path);
        let dot = files.join(".git");
        let repository = if dot.is_dir() {
            dot
        } else {
            // It may name its repository by the way from where it was at home.
            let home = halves.home_files.join(&inside).join(".git");
            let target = discover::target(&dot)?.unwrap_or_default();
            let from = target.strip_prefix(&files).unwrap_or(&target);
            let target = simplify(&home.parent().unwrap_or(&home).join(from));
            match target.strip_prefix(simplify(&halves.home_admin)) {
                Ok(rest) => halves.admin.join(rest),
                Err(_) => target,
            }
        };
        if !repository.starts_with(&halves.admin) {
            self.commits_only_here(&repository, &inside)?;
        }
        let head = Git::new(without_files(&repository), "rev-parse")
            .args(["--verify", "HEAD"])
            .run()?;
        if Oid::from_answer("rev-parse", &head)? != entry.oid {
            self.findings.reasons.push(Reason::Submodule {
                path: inside.clone(),
                why: "is at another commit".to_owned(),
            });
        }
        for what in in_progress(&repository) {
            self.findings.reasons.push(Reason::Submodule {
                path: inside.clone(),
                why: format!("{what} in progress"),
            });
        }
        let place = Place::Worktree {
            admin: &repository,
            common: &repository,
            files: &files,
        };
        self.tree(
            &Tree {
                place,
                files: &files,
                inside: &inside,
            },
            halves,
        )
    }

    /// The repositories of submodules live in the private directory of the
    /// worktree and go with it, also those that are not checked out now.
    fn modules(&mut self, directory: &Path) -> Result<()> {
        let mut waiting = vec![directory.to_owned()];
        while let Some(path) = waiting.pop() {
            let entries = match fs::read_dir(&path) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(Error::file(path)(error)),
            };
            if path.join("HEAD").exists() && path.join("objects").exists() {
                let name = path.strip_prefix(directory).unwrap_or(&path).to_owned();
                self.commits_only_here(&path, &name)?;
                waiting.push(path.join("modules"));
                continue;
            }
            for entry in entries {
                let entry = entry.map_err(Error::file(&path))?;
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    waiting.push(entry.path());
                }
            }
        }
        Ok(())
    }

    fn commits_only_here(&mut self, repository: &Path, name: &Path) -> Result<()> {
        let place = without_files(repository);
        let mut why = Vec::new();
        let own = fs::read_dir(repository.join("worktrees"));
        if own.is_ok_and(|mut entries| entries.next().is_some()) {
            why.push("has a worktree of its own".to_owned());
        }
        let answer = Git::new(place, "rev-list")
            .args([
                "--count",
                "--all",
                "--reflog",
                "HEAD",
                "--not",
                "--remotes",
                "--",
            ])
            .run()?;
        let commits = String::from_utf8_lossy(&answer)
            .trim()
            .parse::<u64>()
            .unwrap_or(u64::MAX);
        if commits > 0 {
            why.push(format!("{} on no remote branch", count(commits, "commit")));
        }
        let mut large = fs::read_dir(repository.join("lfs/objects"))
            .into_iter()
            .flatten();
        if large.next().is_some() {
            why.push("large files of LFS that may not have been pushed".to_owned());
        }
        self.findings
            .reasons
            .extend(why.into_iter().map(|why| Reason::Submodule {
                path: name.to_owned(),
                why,
            }));
        Ok(())
    }
}

impl Tree<'_> {
    fn within(&self, paths: &[PathBuf]) -> Vec<PathBuf> {
        paths.iter().map(|path| self.inside.join(path)).collect()
    }
}

fn relative(paths: Vec<PathBuf>, root: &Path) -> Vec<PathBuf> {
    let paths = paths.into_iter();
    paths
        .map(|path| path.strip_prefix(root).map_or(path.clone(), Path::to_owned))
        .collect()
}

fn sorted(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.sort();
    paths
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// The repository of a submodule, for commands that need no files. Its settings
/// name the place of the files at home, which may be empty now.
fn without_files(repository: &Path) -> Place<'_> {
    Place::Worktree {
        admin: repository,
        common: repository,
        files: repository,
    }
}

/// Resolves the dots of a path without asking the disk, because the path may
/// describe a place that is empty now.
fn simplify(path: &Path) -> PathBuf {
    let mut simple = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => _ = simple.pop(),
            std::path::Component::CurDir => {}
            part => simple.push(part),
        }
    }
    simple
}

/// When git last worked in it.
fn last_use(admin: &Path) -> u64 {
    let files = [
        "index",
        "HEAD",
        "logs/HEAD",
        "gitdir",
        "reftable/tables.list",
    ];
    files
        .iter()
        .filter_map(|file| modified(&admin.join(file)))
        .max()
        .unwrap_or_default()
}

/// What was begun and not finished.
fn in_progress(admin: &Path) -> impl Iterator<Item = &'static str> {
    const TRACES: [(&str, &str); 9] = [
        ("rebase-merge", "a rebase"),
        ("rebase-apply", "a rebase or an am"),
        ("MERGE_HEAD", "a merge"),
        ("CHERRY_PICK_HEAD", "a cherry-pick"),
        ("REVERT_HEAD", "a revert"),
        ("sequencer", "a series of picks"),
        ("BISECT_LOG", "a bisect"),
        ("index.lock", "a command of git that locked the index is"),
        ("NOTES_MERGE_WORKTREE", "a merge of notes"),
    ];
    let there: Vec<_> = TRACES
        .iter()
        .filter(|(file, _)| admin.join(file).exists())
        .collect();
    there.into_iter().map(|(_, what)| *what)
}

/// Asks git what changed. A submodule finds its repository by the way from its
/// home, so that git cannot follow when the worktree was put elsewhere. With
/// submodules git only compares what is staged, and they are examined on their
/// own.
fn status(tree: &Tree, has_submodules: bool) -> Result<Status> {
    let ignored = if has_submodules { "all" } else { "none" };
    let answer = Git::new(tree.place, "status")
        .args([
            "--porcelain=v2",
            "-z",
            "--untracked-files=all",
            "--ignored=matching",
        ])
        .args([&format!("--ignore-submodules={ignored}"), "--no-renames"])
        .run_without_complaint()?;
    let mut status = Status::default();
    if has_submodules {
        status.changed = staged(tree.place)?;
    }
    let mut parts = parts(&answer);
    while let Some(part) = parts.next() {
        let path = |fields: usize| {
            let path = part.splitn(fields, |byte| *byte == b' ').nth(fields - 1);
            path.map(|path| PathBuf::from(OsString::from_vec(path.to_vec())))
        };
        let (list, path) = match part.first() {
            Some(b'1') => (&mut status.changed, path(9)),
            Some(b'2') => {
                parts.next();
                (&mut status.changed, path(10))
            }
            Some(b'u') => (&mut status.changed, path(11)),
            Some(b'?') => (&mut status.untracked, path(2)),
            Some(b'!') => (&mut status.ignored, path(2)),
            _ => (&mut status.changed, None),
        };
        list.push(path.ok_or_else(|| Error::Answer {
            command: "status".to_owned(),
        })?);
    }
    status.changed.sort();
    status.changed.dedup();
    Ok(status)
}

/// The files that differ between the index and the commit.
fn staged(place: Place) -> Result<Vec<PathBuf>> {
    let answer = Git::new(place, "diff-index")
        .args([
            "--cached",
            "--name-only",
            "-z",
            "--no-renames",
            "HEAD",
            "--",
        ])
        .run()?;
    let names = parts(&answer).map(|name| PathBuf::from(OsStr::from_bytes(name)));
    Ok(names.collect())
}

struct Indexed {
    path: PathBuf,
    oid: Oid,
    is_link: bool,
    /// Whether git was told not to look at the file.
    is_skipped: bool,
}

/// Reads the entries of the index that need a closer look: submodules, files
/// with a mark, and attributes.
fn index(place: Place) -> Result<Vec<Indexed>> {
    let answer = git::run(place, "ls-files", ["-z", "-v", "-s"])?;
    let wrong = || Error::Answer {
        command: "ls-files".to_owned(),
    };
    let mut entries = Vec::new();
    for part in parts(&answer) {
        let tab = part.iter().position(|byte| *byte == b'\t');
        let (head, path) = part.split_at(tab.ok_or_else(wrong)?);
        let mut fields = head.split(|byte| *byte == b' ');
        let (Some([tag]), Some(mode), Some(oid)) = (fields.next(), fields.next(), fields.next())
        else {
            return Err(wrong());
        };
        let path = &path[1..];
        let is_link = mode == b"160000";
        let is_skipped = *tag == b'S' || tag.is_ascii_lowercase();
        if is_link || is_skipped || path.ends_with(ATTRIBUTES) {
            entries.push(Indexed {
                path: PathBuf::from(OsStr::from_bytes(path)),
                oid: Oid::parse(oid).ok_or_else(wrong)?,
                is_link,
                is_skipped,
            });
        }
    }
    Ok(entries)
}

const ATTRIBUTES: &[u8] = b".gitattributes";

/// The files that git was told to skip or to take for unchanged, and that did
/// change. They are compared in a copy of the index without those marks.
fn hidden_changes(tree: &Tree, index: &[Indexed]) -> Result<Vec<PathBuf>> {
    let mut names = Vec::new();
    for entry in index
        .iter()
        .filter(|entry| entry.is_skipped && !entry.is_link)
    {
        if fs::symlink_metadata(tree.files.join(&entry.path)).is_ok() {
            names.extend_from_slice(entry.path.as_os_str().as_bytes());
            names.push(0);
        }
    }
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let Place::Worktree { admin, .. } = tree.place else {
        return Ok(Vec::new());
    };
    let folder = tempfile::tempdir().map_err(Error::file(std::env::temp_dir()))?;
    let copy = folder.path().join("index");
    copy_with_time(&admin.join("index"), &copy).map_err(Error::file(admin.join("index")))?;
    let with_copy = |name: &str| Git::new(tree.place, name).env("GIT_INDEX_FILE", &copy);
    for mark in ["--no-assume-unchanged", "--no-skip-worktree"] {
        with_copy("update-index")
            .args([mark, "-z", "--stdin"])
            .input(names.clone())
            .run()?;
    }
    // The exit code only tells that something is not up to date.
    with_copy("update-index")
        .args(["-q", "--refresh"])
        .output()?;
    let answer = with_copy("diff-files")
        .args(["--name-only", "-z", "--no-renames"])
        .run()?;
    let changed: Vec<&[u8]> = parts(&answer).collect();
    let names = parts(&names).filter(|name| changed.contains(name));
    Ok(names
        .map(|name| PathBuf::from(OsStr::from_bytes(name)))
        .collect())
}

/// Copies the index with its time. Git compares that with the time of a file to
/// know when the same second can hide a change.
fn copy_with_time(from: &Path, to: &Path) -> io::Result<()> {
    let time = fs::metadata(from)?.modified()?;
    fs::copy(from, to)?;
    fs::File::options().write(true).open(to)?.set_modified(time)
}

/// The files that go through a filter: those of LFS, and those of another one
/// whose content is not what git would check out, such as the results in a
/// notebook that only its author sees.
fn with_filters(tree: &Tree) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let names = git::run(tree.place, "ls-files", ["-z"])?;
    let answer = Git::new(tree.place, "check-attr")
        .args(["-z", "--stdin", "filter"])
        .input(names)
        .run()?;
    let (mut large, mut filtered) = (Vec::new(), Vec::new());
    let mut fields = parts(&answer);
    while let (Some(name), Some(_), Some(filter)) = (fields.next(), fields.next(), fields.next()) {
        let path = PathBuf::from(OsStr::from_bytes(name));
        match filter {
            b"unspecified" | b"unset" | b"set" => {}
            b"lfs" => large.push(path),
            _ => {
                let on_disk = tree.files.join(&path);
                if !fs::symlink_metadata(&on_disk).is_ok_and(|metadata| metadata.is_file()) {
                    continue;
                }
                let from_git = Git::new(tree.place, "cat-file")
                    .args(["--filters"])
                    .args([git::joined(":", path.as_os_str())])
                    .output()?;
                let content = fs::read(&on_disk).map_err(Error::file(on_disk))?;
                if !from_git.status.success() || from_git.stdout != content {
                    filtered.push(path);
                }
            }
        }
    }
    Ok((large, filtered))
}

/// Whether two regular files hold the same bytes.
fn is_same(path: &Path, metadata: &fs::Metadata, other: &Path) -> Result<bool> {
    const BLOCK: usize = 64 * 1024;
    let same_size = fs::symlink_metadata(other)
        .is_ok_and(|found| found.is_file() && found.len() == metadata.len());
    if !same_size {
        return Ok(false);
    }
    let open = |path: &Path| {
        fs::File::open(path)
            .map(BufReader::new)
            .map_err(Error::file(path))
    };
    let (mut one, mut two) = (open(path)?, open(other)?);
    let (mut left, mut right) = (vec![0; BLOCK], vec![0; BLOCK]);
    loop {
        let length = fill(&mut one, &mut left).map_err(Error::file(path))?;
        let other_length = fill(&mut two, &mut right).map_err(Error::file(other))?;
        if left[..length] != right[..other_length] {
            return Ok(false);
        }
        if length == 0 {
            return Ok(true);
        }
    }
}

fn fill(source: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match source.read(&mut buffer[filled..])? {
            0 => break,
            length => filled += length,
        }
    }
    Ok(filled)
}

const POINTER: &[u8] = b"version https://git-lfs.github.com/spec/";

/// The first bytes of a regular file, or nothing when there is none.
fn beginning(path: &Path) -> Result<Option<Vec<u8>>> {
    if !fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Ok(None);
    }
    let mut start = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(POINTER.len() as u64).read_to_end(&mut start))
        .map_err(Error::file(path))?;
    Ok(Some(start))
}

/// The name and the size of the content that a pointer stands for.
fn pointer_target(pointer: &[u8]) -> Option<(String, u64)> {
    let text = std::str::from_utf8(pointer).ok()?;
    let field = |name: &str| text.lines().find_map(|line| line.strip_prefix(name));
    let oid = field("oid sha256:")?;
    let is_hash = oid.len() == 64 && oid.bytes().all(|byte| byte.is_ascii_hexdigit());
    is_hash.then_some((oid.to_owned(), field("size ")?.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_pointer() {
        let oid = "a".repeat(64);
        let pointer =
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 12\n");
        assert_eq!(pointer_target(pointer.as_bytes()), Some((oid, 12)));
        assert_eq!(pointer_target(b"oid sha256:../../etc\nsize 1\n"), None);
        assert_eq!(pointer_target(b"\xff"), None);
    }

    #[test]
    fn compares_files_to_the_last_byte() {
        let folder = tempfile::tempdir().unwrap();
        let (one, two) = (folder.path().join("one"), folder.path().join("two"));
        let mut content = vec![1; 200_000];
        fs::write(&one, &content).unwrap();
        let metadata = fs::symlink_metadata(&one).unwrap();
        assert!(!is_same(&one, &metadata, &two).unwrap());
        fs::write(&two, &content).unwrap();
        assert!(is_same(&one, &metadata, &two).unwrap());
        content[199_999] = 2;
        fs::write(&two, &content).unwrap();
        assert!(!is_same(&one, &metadata, &two).unwrap());
    }

    #[test]
    fn a_path_is_simplified_without_the_disk() {
        assert_eq!(simplify(Path::new("/a/b/../../c/./d")), Path::new("/c/d"));
    }

    #[test]
    fn names_a_few_files_and_counts_the_rest() {
        let paths = |names: &[&str]| Paths(names.iter().map(PathBuf::from).collect());
        assert_eq!(paths(&["a"]).to_string(), "a");
        assert_eq!(
            paths(&["a", "b c", "d", "e"]).to_string(),
            "a, 'b c' and 2 more"
        );
        let reason = Reason::Untracked(paths(&["a", "b"]));
        assert_eq!(reason.to_string(), "2 files not in git: a, b");
    }
}
