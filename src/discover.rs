//! Finding the repositories in directory trees.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use crate::build;
use crate::error::{Error, Result};
use crate::git::{self, Git, Place};
use crate::parallel;
use crate::signal::Signal;

/// The start of the names under which removed worktrees are kept outside a
/// repository.
pub(crate) const KEPT_BESIDE: &str = ".treebroom-";

#[derive(Debug, Default)]
pub(crate) struct Discovery {
    /// The directories in which git keeps the repositories.
    pub(crate) repositories: BTreeSet<PathBuf>,
    /// Directories of worktrees that were seen.
    pub(crate) worktrees: BTreeSet<PathBuf>,
    /// Worktrees whose repository is gone.
    pub(crate) orphans: BTreeSet<PathBuf>,
    pub(crate) problems: Vec<Error>,
    /// Directories that were not searched, because they are on another file system.
    pub(crate) not_entered: Vec<PathBuf>,
}

#[derive(Debug, Default)]
struct Visit {
    link: Option<Link>,
    below: Vec<PathBuf>,
    not_entered: Vec<PathBuf>,
    problems: Vec<Error>,
}

/// What a directory says about the repository it belongs to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Link {
    Repository(PathBuf),
    Worktree { admin: PathBuf, common: PathBuf },
    Submodule,
    Orphan(PathBuf),
}

/// Searches every path, or finds the repository around it when it holds none.
pub(crate) fn discover(paths: &[PathBuf], signal: &Signal) -> Result<Discovery> {
    let mut discovery = Discovery::default();
    for path in paths {
        let start = fs::canonicalize(path).map_err(Error::file(path))?;
        let device = fs::metadata(&start).map_err(Error::file(path))?.dev();
        let before = (discovery.repositories.len(), discovery.orphans.len());
        let known = discovery.repositories.clone();
        let mut found = false;
        let mut level = vec![start.clone()];
        while !level.is_empty() {
            signal.check()?;
            let visits = parallel::map(&level, |directory| visit(directory, device));
            let mut next = Vec::new();
            for (directory, visit) in level.into_iter().zip(visits) {
                next.extend(visit.below);
                discovery.problems.extend(visit.problems);
                discovery.not_entered.extend(visit.not_entered);
                match visit.link {
                    Some(Link::Repository(common)) => {
                        found |= known.contains(&common);
                        discovery.repositories.insert(common);
                    }
                    Some(Link::Worktree { common, .. }) => {
                        found |= known.contains(&common);
                        discovery.repositories.insert(common);
                        discovery.worktrees.insert(directory);
                    }
                    Some(Link::Orphan(_)) => {
                        discovery.orphans.insert(directory);
                    }
                    Some(Link::Submodule) | None => {}
                }
            }
            level = next;
        }
        if !found && before == (discovery.repositories.len(), discovery.orphans.len()) {
            match around(&start)? {
                Some(common) => _ = discovery.repositories.insert(common),
                None => return Err(Error::NoRepository(path.clone())),
            }
        }
    }
    Ok(discovery)
}

/// The repository that a directory is inside of.
fn around(directory: &Path) -> Result<Option<PathBuf>> {
    let output = Git::new(Place::Directory(directory), "rev-parse")
        .args(["--path-format=absolute", "--git-common-dir"])
        .output()?;
    if output.status.success() {
        let path = git::path(&output.stdout);
        return fs::canonicalize(&path).map(Some).map_err(Error::file(path));
    }
    if String::from_utf8_lossy(&output.stderr).contains("not a git repository") {
        return Ok(None);
    }
    Err(Error::git("rev-parse", &output.stderr, output.status))
}

fn visit(directory: &Path, device: u64) -> Visit {
    let mut visit = Visit::default();
    let entries = match fs::read_dir(directory).and_then(Iterator::collect::<io::Result<Vec<_>>>) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != io::ErrorKind::NotFound {
                visit.problems.push(Error::file(directory)(error));
            }
            return visit;
        }
    };
    let has = |name: &str| entries.iter().any(|entry| entry.file_name() == name);
    if has("HEAD") && has("objects") && has("refs") {
        visit.link = Some(Link::Repository(directory.to_owned()));
        return visit;
    }
    if has(".git") {
        match link(directory) {
            Ok(link) => visit.link = link,
            Err(error) => visit.problems.push(error),
        }
    }
    if has(build::CACHE_TAG) || is_private_to_the_system(directory) {
        return visit;
    }
    for entry in &entries {
        let name = entry.file_name();
        let is_directory = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if !is_directory
            || name == ".git"
            || name == "node_modules"
            || name.as_bytes().starts_with(KEPT_BESIDE.as_bytes())
        {
            continue;
        }
        match entry.metadata() {
            Ok(metadata) if metadata.dev() == device => visit.below.push(entry.path()),
            Ok(_) => visit.not_entered.push(entry.path()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => visit.problems.push(Error::file(entry.path())(error)),
        }
    }
    visit
}

/// Folders of macOS that ask the user for permission when they are opened.
fn is_private_to_the_system(directory: &Path) -> bool {
    cfg!(target_os = "macos")
        && std::env::home_dir().is_some_and(|home| {
            [".Trash", "Library"]
                .iter()
                .any(|name| directory == home.join(name))
        })
}

/// Reads the `.git` of a directory.
pub(crate) fn link(directory: &Path) -> Result<Option<Link>> {
    let dot = directory.join(".git");
    let metadata = match fs::metadata(&dot) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::file(dot)(error)),
    };
    if metadata.is_dir() {
        let common = fs::canonicalize(&dot).map_err(Error::file(&dot))?;
        return Ok(common
            .join("HEAD")
            .exists()
            .then_some(Link::Repository(common)));
    }
    let Some(target) = target(&dot)? else {
        return Ok(None);
    };
    let Ok(admin) = fs::canonicalize(&target) else {
        return Ok(Some(Link::Orphan(target)));
    };
    if let Some(common) = common_of(&admin)? {
        return Ok(Some(Link::Worktree { admin, common }));
    }
    if !admin.join("HEAD").exists() {
        return Ok(Some(Link::Orphan(target)));
    }
    let is_submodule = admin
        .components()
        .any(|part| part == Component::Normal(OsStr::new("modules")));
    Ok(Some(if is_submodule {
        Link::Submodule
    } else {
        Link::Repository(admin)
    }))
}

/// Where a `.git` file points to, as an absolute path.
pub(crate) fn target(file: &Path) -> Result<Option<PathBuf>> {
    let content = read_small(file)?;
    let Some(target) = content.strip_prefix(b"gitdir: ") else {
        return Ok(None);
    };
    let end = target
        .iter()
        .rposition(|byte| !b"\r\n".contains(byte))
        .map_or(0, |last| last + 1);
    let target = Path::new(OsStr::from_bytes(&target[..end]));
    Ok(Some(file.parent().unwrap_or(Path::new("/")).join(target)))
}

/// The repository that the private directory of a worktree belongs to.
pub(crate) fn common_of(admin: &Path) -> Result<Option<PathBuf>> {
    let file = admin.join("commondir");
    let content = match read_small(&file) {
        Ok(content) => content,
        Err(Error::File { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let path = admin.join(git::path(&content));
    fs::canonicalize(&path).map(Some).map_err(Error::file(path))
}

/// Reads a file of git that holds one line, and not more than one could need.
pub(crate) fn read_small(path: &Path) -> Result<Vec<u8>> {
    const LIMIT: u64 = 64 * 1024;
    let mut content = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(LIMIT).read_to_end(&mut content))
        .map_err(Error::file(path))?;
    Ok(content)
}
