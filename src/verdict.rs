//! Deciding for every worktree and branch whether it may go.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::examine::{Around, Build, Files, Findings, Halves, Reason, examine};
use crate::git::{self, Git, Oid};
use crate::graph::Graph;
use crate::measure::Sizes;
use crate::merged::{self, Comparison, Merge};
use crate::parallel;
use crate::processes::Processes;
use crate::reflog;
use crate::repository::{Branch, Head, Linked, Repository, State, Upstream, is_writable};
use crate::text::{age, count, quote};

const DAY: u64 = 86_400;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Rules {
    pub(crate) sizes: Sizes,
    /// After how many days without use something counts as forgotten.
    pub(crate) idle_days: u64,
    /// The time to compare with, in seconds since 1970.
    pub(crate) now: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    /// Nothing in it exists only here, and its work is merged.
    Done,
    /// Clean and not merged, and nobody used it for long.
    Forgotten,
    Keep,
    /// It looks merged and cannot be proven to be.
    Unsure,
    Broken,
}

impl Status {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Forgotten => "forgotten",
            Self::Keep => "keep",
            Self::Unsure => "unsure",
            Self::Broken => "broken",
        }
    }
}

/// What may be removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Removal {
    Nothing,
    /// The worktree goes and its branch stays.
    Worktree,
    /// Both go.
    WorktreeAndBranch,
    Branch,
}

/// One worktree or one branch, and what was decided.
#[derive(Debug, Clone)]
pub(crate) struct Item {
    /// The files, or where they were. None for a branch without a worktree.
    pub(crate) path: Option<PathBuf>,
    pub(crate) admin: Option<PathBuf>,
    pub(crate) branch: Option<OsString>,
    pub(crate) commit: Option<Oid>,
    pub(crate) status: Status,
    pub(crate) reasons: Vec<String>,
    pub(crate) removal: Removal,
    pub(crate) bytes: Option<u64>,
    pub(crate) builds: Vec<Build>,
    /// When it was last used, in seconds since 1970.
    pub(crate) used: u64,
    /// Whether nothing but files that git ignores keeps it.
    pub(crate) has_only_ignored: bool,
    /// What was found in it, to compare with right before it goes.
    pub(crate) findings: Findings,
}

struct Decision {
    status: Status,
    reason: String,
    removes_branch: bool,
}

impl Decision {
    fn new(status: Status, reason: impl Into<String>) -> Self {
        Self {
            status,
            reason: reason.into(),
            removes_branch: false,
        }
    }

    fn done(reason: String) -> Self {
        Self {
            status: Status::Done,
            reason,
            removes_branch: true,
        }
    }
}

struct Judge<'a> {
    repository: &'a Repository,
    rules: Rules,
    processes: &'a Processes,
    merges: HashMap<Oid, Merge>,
    /// Commits that no branch, no remote branch and no tag leads to.
    unreachable: HashSet<Oid>,
    /// The commits that no base has.
    not_merged: Graph,
    /// Those of them that no remote branch has either.
    only_here: Graph,
}

/// Where a repository keeps the content of its large files.
fn large_files(repository: &Repository) -> PathBuf {
    let configured = repository
        .config
        .last("lfs.storage")
        .filter(|path| !path.is_empty());
    repository
        .common
        .join(configured.unwrap_or(OsStr::new("lfs")))
}

/// Examines a worktree of a repository, at home or where it was put.
pub(crate) fn look(
    repository: &Repository,
    worktree: &Linked,
    halves: &Halves,
    sizes: Sizes,
) -> Findings {
    let large_files = large_files(repository);
    let files = match worktree.state {
        State::Present => Files::There,
        _ => Files::Gone,
    };
    let around = Around {
        common: &repository.common,
        main: repository.main.as_deref(),
        disposable: &repository.disposable,
        large_files: &large_files,
        tables: repository.tables,
        has_attributes: repository.has_attributes,
        sizes,
    };
    examine(halves, files, around)
}

impl Linked {
    pub(crate) fn halves(&self) -> Halves {
        Halves {
            files: self.path.clone(),
            admin: self.admin.clone(),
            home_files: self.path.clone(),
            home_admin: self.admin.clone(),
        }
    }
}

/// Judges everything in a repository: worktrees first, then the branches that
/// have none.
pub(crate) fn judge(
    repository: &Repository,
    rules: Rules,
    processes: &Processes,
    findings: &[Findings],
) -> Result<Vec<Item>> {
    let mut tips: Vec<Oid> = repository
        .branches
        .iter()
        .map(|branch| branch.oid.clone())
        .collect();
    for (worktree, findings) in repository.worktrees.iter().zip(findings) {
        if let Head::Detached(oid) = &worktree.head {
            tips.push(oid.clone());
        }
        tips.extend(findings.left_behind.iter().cloned());
    }
    let tips = existing(repository, tips)?;
    let place = repository.place();
    let bases: Vec<&Oid> = repository.bases.iter().map(|base| &base.oid).collect();
    let judge = Judge {
        not_merged: Graph::read(place, &tips, &bases, &[])?,
        only_here: Graph::read(place, &tips, &bases, &["--not", "--remotes"])?,
        merges: merged::find(repository.place(), &repository.bases, &tips)?,
        unreachable: unreachable(repository, &tips)?,
        repository,
        rules,
        processes,
    };
    let pairs: Vec<(&Linked, &Findings)> = repository.worktrees.iter().zip(findings).collect();
    let mut items = parallel::map(&pairs, |(worktree, findings)| {
        judge.worktree(worktree, findings)
    })
    .into_iter()
    .collect::<Result<Vec<_>>>()?;
    let mut in_a_worktree: HashSet<&OsStr> = HashSet::new();
    for head in repository.worktrees.iter().map(|worktree| &worktree.head) {
        if let Head::Branch(name) = head {
            in_a_worktree.insert(name);
        }
    }
    let alone: Vec<&Branch> = repository
        .branches
        .iter()
        .filter(|branch| !in_a_worktree.contains(branch.name.as_os_str()))
        .filter(|branch| !repository.bases.iter().any(|base| base.name == branch.name))
        .collect();
    let branches = parallel::map(&alone, |branch| judge.branch(branch));
    items.extend(branches.into_iter().collect::<Result<Vec<_>>>()?);
    Ok(items)
}

/// The commits that are still there. A log also names some that are not.
fn existing(repository: &Repository, mut tips: Vec<Oid>) -> Result<Vec<Oid>> {
    tips.sort();
    tips.dedup();
    let answer = Git::new(repository.place(), "cat-file")
        .args(["--batch-check=%(objectname) %(objecttype)"])
        .input(git::listed(&tips))
        .run()?;
    let commits = git::lines(&answer).filter_map(|line| Oid::parse(line.strip_suffix(b" commit")?));
    Ok(commits.collect())
}

fn unreachable(repository: &Repository, tips: &[Oid]) -> Result<HashSet<Oid>> {
    let answer = Git::new(repository.place(), "rev-list")
        .args(["--stdin", "--not", "--branches", "--remotes", "--tags"])
        .input(git::listed(tips))
        .run()?;
    let found: HashSet<Oid> = git::lines(&answer).filter_map(Oid::parse).collect();
    Ok(tips
        .iter()
        .filter(|tip| found.contains(tip))
        .cloned()
        .collect())
}

impl Judge<'_> {
    fn idle(&self, used: u64) -> u64 {
        self.rules.now.saturating_sub(used)
    }

    fn is_idle(&self, used: u64) -> bool {
        self.idle(used) >= self.rules.idle_days.saturating_mul(DAY)
    }

    fn worktree(&self, worktree: &Linked, findings: &Findings) -> Result<Item> {
        let mut decision = match self.unusual(worktree) {
            Some(decision) => decision,
            None => self.head(worktree, findings)?,
        };
        let mut obstacles = self.obstacles(worktree, findings);
        let (branch, commit) = match &worktree.head {
            Head::Branch(name) => {
                let known = self.repository.branch(name);
                (Some(name.clone()), known.map(|branch| branch.oid.clone()))
            }
            Head::Detached(oid) => (None, Some(oid.clone())),
        };
        let is_missing = worktree.state == State::Missing;
        let mut removal = match decision.status {
            Status::Done if decision.removes_branch && branch.is_some() => {
                Removal::WorktreeAndBranch
            }
            Status::Done | Status::Forgotten => Removal::Worktree,
            // The entry of a directory that is gone holds nothing but the head.
            Status::Keep | Status::Unsure
                if is_missing
                    && commit
                        .as_ref()
                        .is_some_and(|oid| !self.unreachable.contains(oid)) =>
            {
                Removal::Worktree
            }
            _ => Removal::Nothing,
        };
        if is_missing {
            decision.reason = format!("its directory is not there, {}", decision.reason);
            decision.status = Status::Broken;
        }
        let has_only_ignored = decision.status == Status::Done
            && !obstacles.is_empty()
            && obstacles.len() == findings.reasons.len()
            && findings
                .reasons
                .iter()
                .all(|reason| matches!(reason, Reason::Ignored(_)));
        if obstacles.is_empty() {
            obstacles.push(decision.reason);
        } else {
            removal = Removal::Nothing;
            if decision.status != Status::Broken {
                decision.status = Status::Keep;
            }
            if decision.removes_branch {
                obstacles.push(decision.reason);
            } else {
                obstacles.insert(0, decision.reason);
            }
        }
        Ok(Item {
            path: Some(worktree.path.clone()),
            admin: Some(worktree.admin.clone()),
            branch,
            commit,
            status: decision.status,
            reasons: obstacles,
            removal,
            bytes: (self.rules.sizes == Sizes::Measured).then_some(findings.bytes),
            builds: findings.builds.clone(),
            used: findings.used,
            has_only_ignored,
            findings: findings.clone(),
        })
    }

    /// Worktrees that git cannot work in as they are.
    fn unusual(&self, worktree: &Linked) -> Option<Decision> {
        let repair = |path: &Path| {
            format!(
                "git -C {} worktree repair {}",
                quote(self.repository.directory()),
                quote(path)
            )
        };
        let reason = match &worktree.state {
            State::Present | State::Missing => return None,
            State::Unreachable => {
                "its directory cannot be reached, a disk may be missing".to_owned()
            }
            State::Replaced => "something else is where its files should be".to_owned(),
            State::Unlinked(target) => format!(
                "looks for its repository at {}, repair: {}",
                quote(target),
                repair(&worktree.path)
            ),
            State::Moved(path) => {
                format!(
                    "was moved to {} by hand, repair: {}",
                    quote(path),
                    repair(path)
                )
            }
        };
        Some(Decision::new(Status::Broken, reason))
    }

    /// Everything that forbids to remove a worktree, whatever its branch is.
    fn obstacles(&self, worktree: &Linked, findings: &Findings) -> Vec<String> {
        let mut obstacles = Vec::new();
        if let Some(reason) = &worktree.locked {
            obstacles.push(if reason.is_empty() {
                "locked".to_owned()
            } else {
                format!("locked: {reason}")
            });
        }
        if let Some(user) = self.processes.using(&worktree.path) {
            obstacles.push(format!("in use by {user}"));
        }
        // It is renamed, which changes both directories.
        let around = worktree.path.parent().unwrap_or(&worktree.path);
        if worktree.state == State::Present && !(is_writable(around) && is_writable(&worktree.path))
        {
            obstacles.push("its directory or the one around it is write protected".to_owned());
        }
        obstacles.extend(self.protection());
        obstacles.extend(findings.reasons.iter().map(ToString::to_string));
        let left = findings
            .left_behind
            .iter()
            .filter(|oid| self.unreachable.contains(oid) && !self.is_merged(oid));
        for oid in left {
            obstacles.push(format!(
                "{} is in no branch, and only this worktree leads to it",
                oid.short()
            ));
        }
        if self.has_stash(&worktree.head, &findings.visited) {
            obstacles.push("a stash was made in it".to_owned());
        }
        obstacles
    }

    /// Why nothing at all can be removed from the repository.
    fn protection(&self) -> Option<String> {
        let reason = if !is_writable(&self.repository.common) {
            "its repository is write protected"
        } else if self.repository.has_unreadable_records {
            "a record of an earlier run cannot be read, so undo would not work"
        } else {
            return None;
        };
        Some(reason.to_owned())
    }

    fn is_merged(&self, oid: &Oid) -> bool {
        matches!(
            self.merges.get(oid),
            Some(Merge::Contained { .. } | Merge::SameContent { .. })
        )
    }

    fn has_stash(&self, head: &Head, visited: &[Oid]) -> bool {
        self.repository
            .stashes
            .iter()
            .any(|stash| match (&stash.branch, head) {
                (Some(branch), Head::Branch(name)) => branch == name,
                (None, _) => stash
                    .parent
                    .as_ref()
                    .is_some_and(|parent| visited.contains(parent)),
                (Some(_), Head::Detached(_)) => false,
            })
    }

    fn head(&self, worktree: &Linked, findings: &Findings) -> Result<Decision> {
        let used = findings.used;
        match &worktree.head {
            Head::Branch(name) => {
                let Some(branch) = self.repository.branch(name) else {
                    let reason = format!("its branch {} has no commit", quote(name));
                    return Ok(Decision::new(Status::Keep, reason));
                };
                let others = self
                    .repository
                    .worktrees
                    .iter()
                    .filter(|other| other.path != worktree.path && other.head == worktree.head);
                let main_has_it = self.repository.main_head == worktree.head;
                if others.count() > 0 || main_has_it {
                    return Ok(
                        self.clean("its branch is checked out elsewhere too".to_owned(), used)
                    );
                }
                if let Some(reason) = self.stays(name) {
                    return Ok(Decision::new(Status::Keep, reason));
                }
                self.commits(&branch.oid, used, Some(branch))
            }
            Head::Detached(oid) => {
                let decision = self.commits(oid, used, None)?;
                let safe = decision.status == Status::Done || self.is_merged(oid);
                if safe || !self.unreachable.contains(oid) {
                    return Ok(decision);
                }
                let reason = format!("{}, on a detached head and in no branch", decision.reason);
                Ok(Decision::new(
                    if decision.status == Status::Unsure {
                        Status::Unsure
                    } else {
                        Status::Keep
                    },
                    reason,
                ))
            }
        }
    }

    /// Why a branch stays although all of it is merged.
    fn stays(&self, name: &OsStr) -> Option<&'static str> {
        if self.repository.is_long_lived(name) {
            return Some("a long-lived branch");
        }
        self.repository
            .busy
            .contains(name)
            .then_some("a rebase or bisect elsewhere goes back to the branch")
    }

    /// For something that loses nothing when it goes, and is not finished.
    fn clean(&self, reason: String, used: u64) -> Decision {
        if self.is_idle(used) {
            let reason = format!("{reason}, unused for {}", age(self.idle(used)));
            return Decision::new(Status::Forgotten, reason);
        }
        Decision::new(Status::Keep, reason)
    }

    fn commits(&self, oid: &Oid, used: u64, branch: Option<&Branch>) -> Result<Decision> {
        let name = |base: &OsString| quote(base);
        match self.merges.get(oid) {
            Some(Merge::Contained { base, on_the_line }) => {
                let is_new = *on_the_line && !self.made_commits(branch)?;
                if !is_new {
                    return Ok(Decision::done(format!("merged into {}", name(&base.name))));
                }
                if self.is_idle(used) {
                    let unused = age(self.idle(used));
                    return Ok(Decision::done(format!(
                        "no commits of its own, unused for {unused}"
                    )));
                }
                Ok(Decision::new(
                    Status::Keep,
                    "new, no commits of its own yet",
                ))
            }
            Some(Merge::SameContent {
                base,
                commit,
                is_current,
            }) => {
                let (base, commit) = (name(&base.name), commit.short());
                Ok(Decision::done(if *is_current {
                    format!("all of it is in {base} since {commit}")
                } else {
                    format!("all of it came into {base} with {commit} and changed there later")
                }))
            }
            Some(Merge::Unknown { base, why }) => Ok(Decision::new(
                Status::Unsure,
                format!("cannot be compared with {}: {why}", name(&base.name)),
            )),
            Some(Merge::Resembles {
                base,
                commit,
                differs,
                how,
            }) => {
                let file = quote(OsStr::from_bytes(differs));
                let reason = format!(
                    "{} of {} changed the same files, but {}",
                    commit.short(),
                    name(&base.name),
                    match how {
                        Comparison::Absent => {
                            format!("the content of {file} is not here to compare")
                        }
                        Comparison::TooLarge => format!("{file} is too large to compare"),
                        _ => format!("{file} is not the same"),
                    }
                );
                let decision = self.clean(reason, used);
                Ok(match decision.status {
                    Status::Keep => Decision::new(Status::Unsure, decision.reason),
                    _ => decision,
                })
            }
            Some(Merge::Nothing) => Ok(Decision::new(
                Status::Unsure,
                "its commits undo each other, so there is nothing to compare",
            )),
            Some(Merge::No) | None => Ok(self.clean(self.open(oid, branch), used)),
        }
    }

    /// Whether commits were made on a branch, as far as git remembers.
    fn made_commits(&self, branch: Option<&Branch>) -> Result<bool> {
        let Some(branch) = branch else {
            return Ok(false);
        };
        Ok(self
            .repository
            .log(&branch.name)?
            .iter()
            .any(reflog::Entry::made_a_commit))
    }

    /// Describes work that is not merged.
    fn open(&self, oid: &Oid, branch: Option<&Branch>) -> String {
        if self.repository.bases.is_empty() {
            return "no branch to compare with, name one with --base".to_owned();
        }
        let all = self.not_merged.count(oid);
        if !self.repository.has_remote() {
            return format!("{} not merged", count(all, "commit"));
        }
        let here = self.only_here.count(oid);
        let mut text = match here {
            0 => format!("{} not merged, on a remote branch", count(all, "commit")),
            here if here == all => format!("{} not merged and only here", count(all, "commit")),
            here => format!("{} not merged, {here} only here", count(all, "commit")),
        };
        if branch.is_some_and(|branch| branch.upstream == Upstream::Gone) {
            text.push_str(", the remote branch is gone");
        }
        text
    }

    fn branch(&self, branch: &Branch) -> Result<Item> {
        let log = self.repository.log(&branch.name)?;
        let used = log.last().map_or(branch.committed, |entry| entry.time);
        let is_current = self.repository.main_head == Head::Branch(branch.name.clone());
        let mut decision = if is_current {
            Decision::new(Status::Keep, "checked out")
        } else if let Some(reason) = self.stays(&branch.name) {
            Decision::new(Status::Keep, reason)
        } else {
            self.commits(&branch.oid, used, Some(branch))?
        };
        let mut reasons = Vec::new();
        if decision.status == Status::Done {
            if self.has_stash(&Head::Branch(branch.name.clone()), &[]) {
                reasons.push("a stash was made on it".to_owned());
            }
            reasons.extend(self.protection());
        }
        if !reasons.is_empty() {
            decision.status = Status::Keep;
        }
        reasons.push(decision.reason);
        Ok(Item {
            path: None,
            admin: None,
            branch: Some(branch.name.clone()),
            commit: Some(branch.oid.clone()),
            status: decision.status,
            reasons,
            removal: if decision.status == Status::Done {
                Removal::Branch
            } else {
                Removal::Nothing
            },
            bytes: None,
            builds: Vec::new(),
            used,
            has_only_ignored: false,
            findings: Findings::default(),
        })
    }
}
