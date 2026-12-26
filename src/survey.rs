//! The whole picture: every repository under some paths, judged.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use crate::archive::{self, Archive, Kept, Unreadable};
use crate::discover::{Discovery, discover};
use crate::error::{Error, Result};
use crate::examine::Findings;
use crate::measure::Sizes;
use crate::parallel;
use crate::processes::Processes;
use crate::repository::{Choices, Linked, Repository, by_admin, seconds};
use crate::signal::Signal;
use crate::text::quote;
use crate::verdict::{Item, Rules, judge, look};

#[derive(Debug)]
pub(crate) struct Surveyed {
    pub(crate) repository: Repository,
    pub(crate) items: Vec<Item>,
    /// What was removed and can come back.
    pub(crate) kept: Vec<Kept>,
}

#[derive(Debug)]
pub(crate) struct Survey {
    pub(crate) repositories: Vec<Surveyed>,
    /// Worktrees whose repository is gone.
    pub(crate) orphans: Vec<PathBuf>,
    /// Directories that point to the worktree of another directory.
    pub(crate) copies: Vec<(PathBuf, PathBuf)>,
    pub(crate) problems: Vec<Error>,
    pub(crate) notes: Vec<String>,
}

/// What to look at and how.
#[derive(Debug)]
pub(crate) struct Request<'a> {
    pub(crate) paths: &'a [PathBuf],
    pub(crate) choices: Choices,
    pub(crate) sizes: Sizes,
    pub(crate) idle_days: u64,
}

pub(crate) fn survey(
    request: &Request,
    signal: &Signal,
    progress: impl Fn(usize, usize) + Sync,
) -> Result<Survey> {
    let discovery = discover(request.paths, signal)?;
    let known = by_admin(&discovery.worktrees);
    let Discovery {
        repositories,
        orphans,
        mut problems,
        not_entered,
        ..
    } = discovery;
    let commons: Vec<PathBuf> = repositories.into_iter().collect();
    let loaded = parallel::map(&commons, |common| {
        let seen = known.get(common).map_or_default(Vec::as_slice);
        Repository::load(common, seen, &request.choices)
    });
    let mut repositories = Vec::new();
    for repository in loaded {
        match repository {
            Ok(repository) => repositories.push(repository),
            Err(error) => problems.push(error),
        }
    }
    signal.check()?;
    let copies = copies(&repositories, &known);
    let worktrees: Vec<(&Repository, &Linked)> = repositories
        .iter()
        .flat_map(|repository| {
            repository
                .worktrees
                .iter()
                .map(move |worktree| (repository, worktree))
        })
        .collect();
    let done = AtomicUsize::new(0);
    let look = |(repository, worktree): &(&Repository, &Linked)| {
        if signal.check().is_err() {
            return Findings::default();
        }
        let findings = look(repository, worktree, &worktree.halves(), request.sizes);
        progress(done.fetch_add(1, Ordering::Relaxed) + 1, worktrees.len());
        findings
    };
    let places: HashSet<&Path> = worktrees
        .iter()
        .map(|(_, worktree)| &*worktree.path)
        .collect();
    let (processes, findings) = std::thread::scope(|scope| {
        let processes = scope.spawn(|| Processes::look(&places));
        let findings = parallel::map(&worktrees, look);
        (processes.join().unwrap_or_default(), findings)
    });
    signal.check()?;
    let rules = Rules {
        sizes: request.sizes,
        idle_days: request.idle_days,
        now: seconds(SystemTime::now()),
    };
    let mut findings = findings.into_iter();
    let owned = |mut repository: Repository| {
        let archive = archive::read(&repository.common).unwrap_or_else(|error| Archive {
            kept: Vec::new(),
            unreadable: vec![Unreadable {
                run: String::new(),
                error,
            }],
        });
        repository.has_unreadable_records = !archive.unreadable.is_empty();
        problems.extend(archive.unreadable.into_iter().map(|bad| bad.error));
        let own: Vec<Findings> = findings.by_ref().take(repository.worktrees.len()).collect();
        (repository, own, archive.kept)
    };
    let owned: Vec<(Repository, Vec<Findings>, Vec<Kept>)> =
        repositories.into_iter().map(owned).collect();
    let judged = parallel::map(&owned, |(repository, findings, _)| {
        signal.check()?;
        judge(repository, rules, &processes, findings)
    });
    signal.check()?;
    let mut surveyed = Vec::new();
    for ((repository, _, kept), items) in owned.into_iter().zip(judged) {
        match items {
            Ok(items) => surveyed.push(Surveyed {
                repository,
                items,
                kept,
            }),
            Err(Error::Stopped) => return Err(Error::Stopped),
            Err(error) => problems.push(Error::Refused(format!(
                "{} is not judged: {error}",
                quote(repository.directory())
            ))),
        }
    }
    Ok(Survey {
        repositories: surveyed,
        orphans: orphans.into_iter().collect(),
        copies,
        problems,
        notes: notes(&not_entered, processes.unknown),
    })
}

/// What was not looked at, in words.
fn notes(not_entered: &[PathBuf], unknown: Option<String>) -> Vec<String> {
    let mut notes: Vec<String> = not_entered
        .iter()
        .map(|path| {
            format!(
                "{} was not searched, it is another file system",
                quote(path)
            )
        })
        .collect();
    if let Some(reason) = unknown {
        notes.push(format!("nothing is known about running programs: {reason}"));
    }
    notes
}

/// Directories that a search saw and that git knows under another path.
fn copies(
    repositories: &[Repository],
    known: &HashMap<PathBuf, Vec<(PathBuf, PathBuf)>>,
) -> Vec<(PathBuf, PathBuf)> {
    let mut copies = Vec::new();
    for repository in repositories {
        for (admin, seen) in known.get(&repository.common).into_iter().flatten() {
            let home = repository
                .worktrees
                .iter()
                .find(|worktree| worktree.admin == *admin);
            if let Some(home) = home.filter(|home| home.path != *seen && home.path.exists()) {
                copies.push((seen.clone(), home.path.clone()));
            }
        }
    }
    copies
}

/// Shows on a terminal how far the work is, once it takes long enough.
#[derive(Debug)]
pub(crate) struct Meter {
    start: Instant,
    shown: AtomicUsize,
    is_wanted: bool,
}

impl Meter {
    pub(crate) fn new(is_wanted: bool) -> Self {
        Self {
            start: Instant::now(),
            shown: AtomicUsize::new(0),
            is_wanted,
        }
    }

    pub(crate) fn show(&self, done: usize, all: usize) {
        use std::io::Write;
        const PATIENCE: Duration = Duration::from_millis(500);
        if self.is_wanted && self.start.elapsed() > PATIENCE {
            self.shown.store(1, Ordering::Relaxed);
            _ = write!(
                std::io::stderr(),
                "\r\x1b[Kexamined {done} of {all} worktrees"
            );
        }
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        use std::io::Write;
        if self.shown.load(Ordering::Relaxed) > 0 {
            _ = write!(std::io::stderr(), "\r\x1b[K");
        }
    }
}
