//! Removing what may go, one item at a time.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::archive::{Due, Kept, Plan, PlannedBranch, PlannedWorktree, Stage, is_being_collected};
use crate::error::{Error, Result};
use crate::examine::{Findings, Halves};
use crate::git;
use crate::measure::Sizes;
use crate::processes::Processes;
use crate::repository::{Linked, Repository, checked_out, seconds};
use crate::text::quote;
use crate::verdict::{Item, Removal, look};

/// What became of one item.
#[derive(Debug)]
pub(crate) enum Outcome {
    Removed {
        /// Space that is free now.
        freed: u64,
        /// Space that is free once the undo copy is gone too.
        kept: u64,
    },
    /// It stays, because it is no longer what it was when it was judged.
    Left(String),
}

/// One run over any number of repositories.
#[derive(Debug)]
pub(crate) struct Run<'a> {
    pub(crate) name: &'a str,
}

impl Run<'_> {
    /// Removes an item. Whatever goes wrong puts it back.
    pub(crate) fn remove(
        &self,
        repository: &Repository,
        item: &Item,
        processes: &Processes,
    ) -> Result<Outcome> {
        let worktree = item.admin.as_ref().and_then(|admin| {
            repository
                .worktrees
                .iter()
                .find(|worktree| worktree.admin == *admin)
        });
        if let Some(reason) = what_changed(repository, item, worktree, processes)? {
            return Ok(Outcome::Left(reason));
        }
        let mut commits = item.findings.visited.clone();
        commits.extend_from_slice(&item.findings.left_behind);
        let branch = match (&item.branch, &item.commit) {
            (Some(name), Some(commit)) if removes_branch(item) => {
                let log = repository.log(name)?;
                commits.extend(
                    log.into_iter()
                        .flat_map(|entry| entry.old.into_iter().chain([entry.new])),
                );
                Some(PlannedBranch {
                    name: name.clone(),
                    commit: commit.clone(),
                    log: repository.log_as_file(name)?,
                })
            }
            _ => None,
        };
        let has_files =
            worktree.is_some_and(|worktree| worktree.state == crate::repository::State::Present);
        let large = || item.builds.iter().filter(|build| !build.is_small);
        let builds: u64 = large().map(|build| build.bytes).sum();
        let bytes = item.findings.bytes.saturating_sub(builds);
        let mut kept = Kept::begin(Plan {
            common: &repository.common,
            run: self.name,
            time: seconds(SystemTime::now()),
            worktree: worktree.map(|worktree| PlannedWorktree {
                path: worktree.path.clone(),
                admin: worktree.admin.clone(),
                has_files,
            }),
            branch,
            needed: item.commit.iter().cloned().collect(),
            commits,
            bytes: item.findings.bytes,
        })?;
        let taken = take(repository, item, worktree, &mut kept);
        match taken {
            Ok(None) => {}
            Ok(Some(reason)) => {
                kept.put_back()?;
                return Ok(Outcome::Left(reason));
            }
            Err(error) => {
                return Err(match kept.put_back() {
                    Ok(()) => error,
                    Err(worse) => Error::Refused(format!(
                        "{error}. It could not be put back: {worse}. It is kept in run {}",
                        kept.run
                    )),
                });
            }
        }
        let builds_paths: Vec<PathBuf> = large().map(|build| build.path.clone()).collect();
        kept.finish(&builds_paths, bytes).map_err(|error| {
            Error::Refused(format!("is removed, but not all of it is deleted: {error}"))
        })?;
        Ok(Outcome::Removed {
            freed: builds,
            kept: bytes,
        })
    }
}

/// Looks once more, because the question may have been open for hours.
fn what_changed(
    repository: &Repository,
    item: &Item,
    worktree: Option<&Linked>,
    processes: &Processes,
) -> Result<Option<String>> {
    if is_being_collected(&repository.common) {
        return Ok(Some("git is cleaning up the repository now".to_owned()));
    }
    if let Some(name) = item.branch.as_ref().filter(|_| removes_branch(item)) {
        let own = worktree.map(|worktree| worktree.admin.as_path());
        if checked_out(&repository.common, own)?.contains(name) {
            return Ok(Some(
                "its branch is checked out elsewhere by now".to_owned(),
            ));
        }
    }
    if let (Some(name), Some(commit)) = (&item.branch, &item.commit)
        && git::branch_commit(&repository.common, name)?.as_ref() != Some(commit)
    {
        let reason = "changed meanwhile: its commit is another one";
        return Ok(Some(reason.to_owned()));
    }
    if !repository.bases_stand()? {
        return Ok(Some(
            "a branch that it was merged into was reset meanwhile".to_owned(),
        ));
    }
    let Some(worktree) = worktree else {
        return Ok(None);
    };
    if worktree.admin.join("locked").exists() {
        return Ok(Some("locked by now".to_owned()));
    }
    if let Some(user) = processes.using(&worktree.path) {
        return Ok(Some(format!("in use by {user} by now")));
    }
    let now = look(repository, worktree, &worktree.halves(), Sizes::Skipped);
    Ok(difference(&item.findings, &now))
}

fn removes_branch(item: &Item) -> bool {
    matches!(item.removal, Removal::Branch | Removal::WorktreeAndBranch)
}

/// Takes the worktree away and examines it where nobody works in it any more.
/// Only then the branch goes. Gives a reason when all of it has to come back.
fn take(
    repository: &Repository,
    item: &Item,
    worktree: Option<&Linked>,
    kept: &mut Kept,
) -> Result<Option<String>> {
    if let Some(worktree) = worktree {
        kept.take_worktree()?;
        let halves = Halves {
            files: kept.files(),
            admin: kept.admin(),
            home_files: worktree.path.clone(),
            home_admin: worktree.admin.clone(),
        };
        let now = look(repository, worktree, &halves, Sizes::Skipped);
        if let Some(difference) = difference(&item.findings, &now) {
            return Ok(Some(difference));
        }
    }
    if !kept.hold_on()? {
        return Ok(Some(
            "git removed objects from the repository meanwhile".to_owned(),
        ));
    }
    kept.take_branch()?;
    Ok(None)
}

/// Why an item is not what it was when it was judged.
fn difference(before: &Findings, now: &Findings) -> Option<String> {
    if let Some(reason) = now.reasons.first() {
        return Some(format!("changed meanwhile: {reason}"));
    }
    if before.head != now.head || before.left_behind != now.left_behind {
        return Some("changed meanwhile: its commit is another one".to_owned());
    }
    let paths = |findings: &Findings| -> Vec<PathBuf> {
        findings
            .builds
            .iter()
            .map(|build| build.path.clone())
            .collect()
    };
    // Only what the plan named may be deleted.
    let named = paths(before);
    let new = paths(now).into_iter().find(|path| !named.contains(path))?;
    Some(format!("changed meanwhile: {} is new", quote(new)))
}

const DAY: u64 = 86_400;

/// Whether something was kept for longer than this many days.
pub(crate) fn is_older(kept: &Kept, days: u64, now: u64) -> bool {
    now.saturating_sub(kept.record.time) >= days.saturating_mul(DAY)
}

/// Whether the time of a copy is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Expiry {
    No,
    /// It is, as far as this clock tells. A clock can be wrong, so a run a day
    /// later has to find the same.
    Due,
    Over,
}

pub(crate) fn expiry(kept: &Kept, days: u64, now: u64) -> Expiry {
    let record = &kept.record;
    if record.state == Stage::Deleting || (record.state == Stage::Kept && days == 0) {
        return Expiry::Over;
    }
    if record.state != Stage::Kept || !is_older(kept, days, now) {
        return Expiry::No;
    }
    match record.due {
        Some(due) if due.days >= days && now >= due.time.saturating_add(DAY) => Expiry::Over,
        _ => Expiry::Due,
    }
}

/// What the record of a copy should say about its age: that it was found too old
/// now or before, and nothing when that was the mistake of a wrong clock.
pub(crate) fn next_due(kept: &Kept, days: u64, now: u64) -> Option<Due> {
    let is_believed = |due: &Due| due.time <= now && is_older(kept, due.days, now);
    let known = kept.record.due.filter(is_believed);
    let is_enough = known.is_some_and(|due| due.days >= days);
    if expiry(kept, days, now) == Expiry::Due && !is_enough {
        return Some(Due { time: now, days });
    }
    known
}

/// The name of an item that is kept, for people.
pub(crate) fn title(kept: &Kept, here: &Path) -> String {
    let branch = kept
        .record
        .branch
        .as_ref()
        .map(|branch| quote(branch.name.name()));
    match (&kept.record.worktree, branch) {
        (Some(worktree), Some(branch)) => {
            format!(
                "{} [{branch}]",
                crate::text::short(&worktree.path.path(), here)
            )
        }
        (Some(worktree), None) => crate::text::short(&worktree.path.path(), here),
        (None, branch) => format!("branch {}", branch.unwrap_or_default()),
    }
}
