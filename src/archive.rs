//! What was removed and can come back.
//!
//! A worktree is not deleted. Its two halves, the files and the directory git
//! keeps for it, are renamed into the repository, so that they come back as
//! they were. One reference keeps every commit that only they led to.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::discover::{KEPT_BESIDE, target};
use crate::error::{Error, Result};
use crate::git::{self, Git, Oid, Place};
use crate::reflog;
use crate::repository::{checked_out, is_writable};
use crate::text::quote;

const FOLDER: &str = "treebroom";
const RECORD: &str = "json";
const FILES: &str = "files";
/// It lies as deep as at home, because git finds the repository from it by
/// going up two directories.
const ADMIN: &str = "admin";
const BRANCH_LOG: &str = "log";
const LOG_COPY: &str = "copy";
/// The start of the name of a record that is being written.
const HALF_WRITTEN: &str = ".record-";
/// What the log of a branch says that was brought back.
const BROUGHT_BACK: &str = "branch: brought back by treebroom";
const VERSION: u32 = 1;

/// Bytes that are text most of the time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Bytes {
    Text(String),
    Raw { bytes: Vec<u8> },
}

impl Bytes {
    pub(crate) fn new(name: impl AsRef<OsStr>) -> Self {
        let bytes = name.as_ref().as_bytes();
        match std::str::from_utf8(bytes) {
            Ok(text) => Self::Text(text.to_owned()),
            Err(_) => Self::Raw {
                bytes: bytes.to_vec(),
            },
        }
    }

    pub(crate) fn name(&self) -> OsString {
        match self {
            Self::Text(text) => OsString::from(text),
            Self::Raw { bytes } => OsString::from_vec(bytes.clone()),
        }
    }

    pub(crate) fn path(&self) -> PathBuf {
        PathBuf::from(self.name())
    }
}

/// Everything that is needed to bring one item back.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Record {
    version: u32,
    pub(crate) time: u64,
    pub(crate) state: Stage,
    pub(crate) worktree: Option<KeptWorktree>,
    pub(crate) branch: Option<KeptBranch>,
    /// Space that is still taken.
    pub(crate) bytes: u64,
    #[serde(default)]
    pub(crate) due: Option<Due>,
}

/// When a run first found that a copy was older than a number of days.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Due {
    pub(crate) time: u64,
    pub(crate) days: u64,
}

/// How far a removal is. A program can be killed in each of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stage {
    /// Being taken away, so that anything may still be at home.
    Removing,
    /// Complete, and ready to come back.
    Kept,
    /// Being deleted for good, so that anything may be missing.
    Deleting,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct KeptWorktree {
    /// Where the files were.
    pub(crate) path: Bytes,
    /// The name of the directory git kept for it.
    pub(crate) name: Bytes,
    /// The place of the files when they are not in the repository, because that
    /// is on another file system.
    beside: Option<Bytes>,
    /// Whether there were files at all.
    pub(crate) had_files: bool,
    /// Build directories that were deleted at once.
    pub(crate) builds: Vec<Bytes>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct KeptBranch {
    pub(crate) name: Bytes,
    commit: String,
    /// The settings of the branch, such as its upstream and description.
    settings: Vec<(Bytes, Bytes)>,
}

/// One removed item in the repository it came from.
#[derive(Debug, Clone)]
pub(crate) struct Kept {
    pub(crate) common: PathBuf,
    pub(crate) run: String,
    number: u64,
    has_taken_branch: bool,
    /// The objects that a reference holds since this run.
    held: Vec<Oid>,
    pub(crate) record: Record,
}

/// Keeps a second program out of the same repository.
#[derive(Debug)]
pub(crate) struct Lock(#[expect(dead_code, reason = "closing the file ends the lock")] fs::File);

impl Lock {
    pub(crate) fn take(common: &Path) -> Result<Self> {
        let folder = common.join(FOLDER);
        private_folder(&folder)?;
        let path = folder.join("lock");
        let file = fs::File::create(&path).map_err(Error::file(&path))?;
        match file.try_lock() {
            Ok(()) => {
                sweep(&folder)?;
                Ok(Self(file))
            }
            Err(fs::TryLockError::WouldBlock) => Err(Error::Refused(format!(
                "another treebroom is at work in {}",
                quote(common)
            ))),
            Err(fs::TryLockError::Error(error)) => Err(Error::file(path)(error)),
        }
    }
}

/// Removes the small files of a program that was killed before it wrote its
/// record. A worktree is never among them, because its record comes first.
fn sweep(folder: &Path) -> Result<()> {
    for entry in fs::read_dir(folder).map_err(Error::file(folder))? {
        let entry = entry.map_err(Error::file(folder))?;
        let (path, name) = (entry.path(), entry.file_name());
        let has_record = path.with_extension(RECORD).exists();
        let end = path.extension().unwrap_or_default();
        let is_small = [BRANCH_LOG, LOG_COPY].iter().any(|kind| end == *kind);
        let is_half_written = name.as_bytes().starts_with(HALF_WRITTEN.as_bytes());
        if (is_small && !has_record) || is_half_written {
            fs::remove_file(&path).map_err(Error::file(&path))?;
        }
    }
    Ok(())
}

fn private_folder(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(Error::file(path))
}

/// The name of a run: the time in UTC, such as 20261224-180000.
pub(crate) fn run_name(time: u64) -> String {
    const DAY: u64 = 86_400;
    // Days are counted from the first of March of the year 0, so that a leap
    // day is the last day of its year.
    let days = time / DAY + 719_468;
    let era = days / 146_097;
    let day = days % 146_097;
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    let second = time % DAY;
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        second / 3600,
        second / 60 % 60,
        second % 60
    )
}

/// What is about to be removed.
#[derive(Debug)]
pub(crate) struct Plan<'a> {
    pub(crate) common: &'a Path,
    pub(crate) run: &'a str,
    pub(crate) time: u64,
    pub(crate) worktree: Option<PlannedWorktree>,
    pub(crate) branch: Option<PlannedBranch>,
    /// The commits that are checked out, which have to be there.
    pub(crate) needed: Vec<Oid>,
    /// Commits to keep, some of which may be gone already.
    pub(crate) commits: Vec<Oid>,
    pub(crate) bytes: u64,
}

#[derive(Debug)]
pub(crate) struct PlannedWorktree {
    pub(crate) path: PathBuf,
    pub(crate) admin: PathBuf,
    pub(crate) has_files: bool,
}

#[derive(Debug)]
pub(crate) struct PlannedBranch {
    pub(crate) name: OsString,
    pub(crate) commit: Oid,
    /// Its log, in the form in which git keeps it as a file.
    pub(crate) log: Vec<u8>,
}

impl Kept {
    /// Writes down what will be removed and makes its commits last. Nothing is
    /// removed yet.
    pub(crate) fn begin(plan: Plan) -> Result<Self> {
        private_folder(&plan.common.join(FOLDER))?;
        let mut number = 1;
        while exists(&part(plan.common, plan.run, number, RECORD)) {
            number += 1;
        }
        let branch = match plan.branch {
            Some(branch) => {
                let log = part(plan.common, plan.run, number, BRANCH_LOG);
                fs::write(&log, branch.log).map_err(Error::file(log))?;
                Some(KeptBranch {
                    settings: settings(plan.common, &branch.name)?,
                    name: Bytes::new(&branch.name),
                    commit: branch.commit.as_str().to_owned(),
                })
            }
            None => None,
        };
        let worktree = plan.worktree.map(|worktree| KeptWorktree {
            path: Bytes::new(&worktree.path),
            name: Bytes::new(worktree.admin.file_name().unwrap_or_default()),
            beside: None,
            had_files: worktree.has_files,
            builds: Vec::new(),
        });
        let mut kept = Self {
            common: plan.common.to_owned(),
            run: plan.run.to_owned(),
            number,
            has_taken_branch: false,
            held: Vec::new(),
            record: Record {
                version: VERSION,
                time: plan.time,
                state: Stage::Removing,
                worktree,
                branch,
                bytes: plan.bytes,
                due: None,
            },
        };
        kept.save()?;
        if let Err(error) = kept.hold(&plan.needed, plan.commits) {
            // Nothing went yet, so nothing may be left that says it did. A
            // reference to a missing object would also stop git gc.
            kept.forget()?;
            return Err(error);
        }
        Ok(kept)
    }

    fn reference(&self) -> String {
        format!("refs/{FOLDER}/{}/{}", self.run, self.number)
    }

    fn part(&self, kind: &str) -> PathBuf {
        part(&self.common, &self.run, self.number, kind)
    }

    /// Writes the record in one step, so that it is never half there.
    fn save(&self) -> Result<()> {
        let path = self.part(RECORD);
        let folder = self.common.join(FOLDER);
        let write = || -> io::Result<()> {
            let mut file = tempfile::Builder::new()
                .prefix(HALF_WRITTEN)
                .tempfile_in(&folder)?;
            serde_json::to_writer(&mut file, &self.record)?;
            file.flush()?;
            file.as_file().sync_all()?;
            file.persist(&path)?;
            fs::File::open(&folder)?.sync_all()
        };
        write().map_err(Error::file(path))
    }

    /// Makes one reference that leads to all the commits. Git may be removing
    /// objects at the same time, so it looks afterwards whether they are there.
    fn hold(&mut self, needed: &[Oid], mut commits: Vec<Oid>) -> Result<()> {
        const ATTEMPTS: usize = 3;
        commits.extend_from_slice(needed);
        commits.sort();
        commits.dedup();
        for _ in 0..ATTEMPTS {
            let there = self.there(&commits)?;
            if !needed.iter().all(|oid| there.contains(oid)) {
                break;
            }
            if there.is_empty() {
                return Ok(());
            }
            self.held = self.refer_to(there)?;
            if self.is_held()? {
                return Ok(());
            }
        }
        Err(Error::Refused(format!(
            "{} loses objects at this moment",
            quote(&self.common)
        )))
    }

    /// Which of these commits the repository has.
    fn there(&self, commits: &[Oid]) -> Result<Vec<Oid>> {
        let answer = Git::new(Place::Repository(&self.common), "cat-file")
            .args(["--batch-check=%(objectname) %(objecttype)"])
            .input(git::listed(commits))
            .run()?;
        let there = git::lines(&answer).filter_map(|line| line.strip_suffix(b" commit"));
        Ok(there.filter_map(Oid::parse).collect())
    }

    /// Looks once more whether everything is held. Only the commit that holds the
    /// others can be written again.
    pub(crate) fn hold_on(&mut self) -> Result<bool> {
        if self.is_held()? {
            return Ok(true);
        }
        let others = self.held.split_last().map_or_default(|(_, others)| others);
        let there = self.there(others)?;
        if there.len() != others.len() {
            return Ok(false);
        }
        self.held = self.refer_to(there)?;
        self.is_held()
    }

    /// Whether everything that the reference should hold is still there.
    fn is_held(&self) -> Result<bool> {
        Ok(self.there(&self.held)?.len() == self.held.len())
    }

    /// Writes a commit that has all the others as parents, and a reference to
    /// it. Gives everything that has to last.
    fn refer_to(&self, mut commits: Vec<Oid>) -> Result<Vec<Oid>> {
        let place = Place::Repository(&self.common);
        let write = |kind: &str, content: String| {
            let answer = Git::new(place, "hash-object")
                .args(["-t", kind, "-w", "--stdin"])
                .input(content)
                .run()?;
            Oid::from_answer("hash-object", &answer)
        };
        let tree = write("tree", String::new())?;
        let person = format!("treebroom <treebroom@localhost> {} +0000", self.record.time);
        let parents = commits.iter().fold(String::new(), |list, commit| {
            list + "parent " + commit.as_str() + "\n"
        });
        let commit = write(
            "commit",
            format!(
                "tree {}\n{parents}author {person}\ncommitter {person}\n\nKept by treebroom for undo\n",
                tree.as_str(),
            ),
        )?;
        let reference = self.reference();
        git::run(place, "update-ref", [&reference, commit.as_str()])?;
        commits.push(commit);
        Ok(commits)
    }

    pub(crate) fn files(&self) -> PathBuf {
        let beside = self
            .record
            .worktree
            .as_ref()
            .and_then(|worktree| worktree.beside.as_ref());
        beside.map_or_else(|| self.part(FILES), Bytes::path)
    }

    pub(crate) fn admin(&self) -> PathBuf {
        self.part(ADMIN)
    }

    fn home_admin(&self, worktree: &KeptWorktree) -> PathBuf {
        self.common.join("worktrees").join(worktree.name.name())
    }

    /// Takes the worktree away by renaming its two halves. What git keeps goes
    /// first: git forgets it as soon as the files are gone, and files without it
    /// are only files.
    pub(crate) fn take_worktree(&mut self) -> Result<()> {
        let Some(worktree) = self.record.worktree.clone() else {
            return Ok(());
        };
        let admin = self.home_admin(&worktree);
        fs::rename(&admin, self.admin()).map_err(Error::file(admin))?;
        if !worktree.had_files {
            return Ok(());
        }
        let home = worktree.path.path();
        match fs::rename(&home, self.files()) {
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
                let name = format!("{KEPT_BESIDE}{}-{}", self.run, self.number);
                let beside = home.with_file_name(name);
                if let Some(worktree) = &mut self.record.worktree {
                    worktree.beside = Some(Bytes::new(&beside));
                }
                self.save()?;
                fs::rename(&home, &beside).map_err(Error::file(&home))?;
            }
            result => result.map_err(Error::file(&home))?,
        }
        if exists(&home) || !exists(&self.files()) {
            return Err(Error::Refused(format!("{} did not move", quote(&home))));
        }
        Ok(())
    }

    /// Deletes the branch, if it still points to the same commit.
    pub(crate) fn take_branch(&mut self) -> Result<()> {
        let Some(branch) = &self.record.branch else {
            return Ok(());
        };
        let place = Place::Repository(&self.common);
        let name = branch.name.name();
        let reference = git::joined("refs/heads/", &name);
        Git::new(place, "update-ref")
            .args(["--no-deref", "-d"])
            .args([&reference, OsStr::new(&branch.commit)])
            .run()?;
        self.has_taken_branch = true;
        if !branch.settings.is_empty() {
            // Settings that stay behind do no harm.
            _ = Git::new(place, "config")
                .args(["--local", "--remove-section"])
                .args([git::joined("branch.", &name)])
                .output()?;
        }
        Ok(())
    }

    /// Deletes the build directories, which are not kept, and closes the record.
    pub(crate) fn finish(&mut self, builds: &[PathBuf], bytes: u64) -> Result<()> {
        let files = self.files();
        if let Some(worktree) = &mut self.record.worktree {
            worktree.builds = builds.iter().map(Bytes::new).collect();
        }
        self.record.state = Stage::Kept;
        self.record.bytes = bytes;
        self.save()?;
        for build in builds {
            delete(&files.join(build))?;
        }
        Ok(())
    }

    /// Undoes a removal that did not come to its end. A branch that was not
    /// taken yet belongs to whoever changed it.
    pub(crate) fn put_back(&mut self) -> Result<()> {
        if !self.has_taken_branch {
            self.record.branch = None;
        }
        self.restore()
    }

    /// Looks whether all of it can come back, and changes nothing.
    pub(crate) fn check(&self) -> Result<()> {
        if self.record.state == Stage::Deleting {
            return Err(Error::Refused(
                "it was already being deleted for good".to_owned(),
            ));
        }
        if let Some(worktree) = &self.record.worktree {
            self.check_worktree(worktree)?;
        }
        if let Some(branch) = &self.record.branch {
            self.check_branch(branch)?;
        }
        Ok(())
    }

    fn check_worktree(&self, worktree: &KeptWorktree) -> Result<()> {
        let refuse = |reason: String| Err(Error::Refused(reason));
        let home = worktree.path.path();
        let has_admin = exists(&self.admin());
        if !has_admin && !worktree.had_files && !is_admin(&self.home_admin(worktree)) {
            return refuse("what git kept of it is gone".to_owned());
        }
        if worktree.had_files {
            let files = self.files();
            match (exists(&files), exists(&home)) {
                (true, true) => {
                    return refuse(format!("{} exists again, move it away first", quote(&home)));
                }
                (false, false) => {
                    return refuse(format!(
                        "its files are not at {}, a disk may be missing",
                        quote(&files)
                    ));
                }
                (true, false) => {
                    if !(has_admin || is_admin(&self.home_admin(worktree))) {
                        return refuse("what git kept of it is gone".to_owned());
                    }
                    if target(&files.join(".git")).ok().flatten().is_none() {
                        return refuse(format!("{} is no worktree any more", quote(&files)));
                    }
                    let around = home.ancestors().skip(1).find(|path| exists(path));
                    if !around.is_some_and(is_writable) {
                        return refuse(format!("{} cannot be made there", quote(&home)));
                    }
                }
                (false, true) => {
                    // The files never went, or are back. They are only the same
                    // ones when no other worktree has them.
                    let points_to = target(&home.join(".git")).ok().flatten();
                    let is_ours = points_to.is_some_and(|admin| is_admin(&admin) != has_admin);
                    if !is_ours {
                        return refuse(format!(
                            "another worktree may be at {} now. Move it away, and the files that were there before to {}",
                            quote(&home),
                            quote(&files)
                        ));
                    }
                }
            }
        }
        self.free_admin(worktree).map(drop)
    }

    /// Brings back whatever of it is not where it was. Works from every state
    /// that a killed removal or a killed undo can leave.
    pub(crate) fn restore(&self) -> Result<()> {
        self.check()?;
        if let Some(branch) = &self.record.branch {
            self.restore_branch(branch)?;
        }
        let Some(worktree) = &self.record.worktree else {
            return self.forget();
        };
        let files = self.files();
        let is_away = exists(&files);
        if self.record.state == Stage::Kept && is_away {
            for build in &worktree.builds {
                // What a killed run left of it does no harm if it stays.
                _ = delete(&files.join(build.path()));
            }
        }
        // The other way round than it went, see take_worktree.
        let home = worktree.path.path();
        let admin = self.free_admin(worktree)?;
        if is_away {
            private_parent(&home)?;
            fs::rename(&files, &home).map_err(Error::file(&home))?;
        }
        if exists(&self.admin()) {
            if admin != self.home_admin(worktree) && worktree.had_files {
                point_to(&home, &admin)?;
            }
            private_parent(&admin)?;
            remove_empty(&admin);
            fs::rename(self.admin(), &admin).map_err(Error::file(&admin))?;
        }
        if worktree.had_files {
            // The repository may have moved since.
            if !self.is_known(&home) {
                let place = Place::Repository(&self.common);
                git::run(place, "worktree", [OsStr::new("repair"), home.as_os_str()])?;
            }
            if !self.is_known(&home) {
                return Err(Error::Refused(format!(
                    "{} is back, but git takes it for another repository",
                    quote(&home)
                )));
            }
        }
        self.forget()
    }

    /// Whether git finds this repository from the files of a worktree.
    fn is_known(&self, files: &Path) -> bool {
        let arguments = ["--path-format=absolute", "--git-common-dir"];
        let answer = git::run(Place::Directory(files), "rev-parse", arguments);
        let found = answer
            .ok()
            .and_then(|answer| fs::canonicalize(git::path(&answer)).ok());
        found.is_some() && found == fs::canonicalize(&self.common).ok()
    }

    /// The place for the directory git keeps for the worktree: the old one, or
    /// one with another name when a newer worktree has that.
    fn free_admin(&self, worktree: &KeptWorktree) -> Result<PathBuf> {
        let admin = self.home_admin(worktree);
        if !exists(&self.admin()) || !exists(&admin) {
            return Ok(admin);
        }
        // Git itself can leave empty directories behind that belong to nothing.
        if !is_admin(&admin) && is_empty(&admin) {
            return Ok(admin);
        }
        let name = worktree.name.name();
        if exists(&self.admin().join("modules")) {
            return Err(Error::Refused(format!(
                "a newer worktree is named {} too, and the submodules of this one depend on the name",
                quote(&name)
            )));
        }
        let folder = self.common.join("worktrees");
        let mut free = (2..).map(|number| {
            let mut other = name.clone();
            other.push(format!("-{number}"));
            folder.join(other)
        });
        Ok(free.find(|path| !exists(path)).unwrap_or(admin))
    }

    fn check_branch(&self, branch: &KeptBranch) -> Result<()> {
        let name = branch.name.name();
        let own = self
            .record
            .worktree
            .as_ref()
            .map(|worktree| self.home_admin(worktree));
        if checked_out(&self.common, own.as_deref())?.contains(&name) {
            return Err(Error::Refused(format!(
                "a newer branch is named {} too and is checked out",
                quote(&name)
            )));
        }
        let commit = Oid::parse(branch.commit.as_bytes());
        match git::branch_commit(&self.common, &name)? {
            Some(found) if Some(&found) != commit.as_ref() => Err(Error::Refused(format!(
                "a newer branch is named {} too, rename it first",
                quote(&name)
            ))),
            None if self.there(commit.as_slice())?.is_empty() => Err(Error::Refused(format!(
                "the commit of {} is gone",
                quote(&name)
            ))),
            _ => Ok(()),
        }
    }

    fn restore_branch(&self, branch: &KeptBranch) -> Result<()> {
        let place = Place::Repository(&self.common);
        let name = branch.name.name();
        let reference = git::joined("refs/heads/", &name);
        let found = git::branch_commit(&self.common, &name)?;
        // What follows is repeated when an undo was killed on the way.
        let log = self.common.join("logs").join(&reference);
        if found.is_none() {
            let steps = fs::read(self.part(BRANCH_LOG)).unwrap_or_default();
            if self.has_tables()? && !steps.is_empty() {
                self.replay(&steps, branch, &name)?;
            } else {
                let nothing = "0".repeat(branch.commit.len());
                Git::new(place, "update-ref")
                    .args(["--create-reflog", "-m", BROUGHT_BACK])
                    .args([&reference, OsStr::new(&branch.commit), OsStr::new(&nothing)])
                    .run()?;
            }
        }
        self.restore_log(&log)?;
        let there = settings(&self.common, &name)?;
        for (key, value) in branch
            .settings
            .iter()
            .filter(|setting| !there.contains(setting))
        {
            git::run(
                place,
                "config",
                [
                    OsStr::new("--local"),
                    OsStr::new("--add"),
                    &key.name(),
                    &value.name(),
                ],
            )?;
        }
        Ok(())
    }

    /// Whether references and their logs are kept in tables instead of files.
    fn has_tables(&self) -> Result<bool> {
        let place = Place::Repository(&self.common);
        let output = Git::new(place, "config")
            .args(["--get", "extensions.refstorage"])
            .output()?;
        Ok(output.stdout.trim_ascii() == b"reftable")
    }

    /// Makes a branch again step by step, as its log tells, because a table
    /// cannot be written like a file. It gets its name at the end, so that a
    /// branch that is not complete has another one.
    fn replay(&self, steps: &[u8], branch: &KeptBranch, name: &OsStr) -> Result<()> {
        let place = Place::Repository(&self.common);
        let other = format!("treebroom-{}-{}", self.run, self.number);
        let reference = format!("refs/heads/{other}");
        git::run(place, "update-ref", ["-d", &reference])?;
        let mut last = "0".repeat(branch.commit.len());
        for step in git::lines(steps).filter_map(reflog::Step::parse) {
            let mut update = Git::new(place, "update-ref")
                .env("GIT_COMMITTER_NAME", step.name)
                .env("GIT_COMMITTER_EMAIL", step.mail)
                .env("GIT_COMMITTER_DATE", step.date)
                .args(["--create-reflog"]);
            if !step.message.is_empty() {
                update = update.args([OsStr::new("-m"), step.message]);
            }
            update.args([&*reference, step.new.as_str(), &last]).run()?;
            step.new.as_str().clone_into(&mut last);
        }
        if last != branch.commit {
            let arguments = [
                "--create-reflog",
                "-m",
                BROUGHT_BACK,
                &reference,
                &branch.commit,
            ];
            git::run(place, "update-ref", arguments)?;
        }
        let arguments = [OsStr::new("-m"), OsStr::new(&other), name];
        git::run(place, "branch", arguments).map(drop)
    }

    /// Puts the old log of a branch in the place of the one that began when it
    /// was brought back.
    fn restore_log(&self, log: &Path) -> Result<()> {
        let old = self.part(BRANCH_LOG);
        let entries = reflog::read(log)?;
        let is_new = |entry: &reflog::Entry| entry.message == BROUGHT_BACK.as_bytes();
        if !(exists(&old) && entries.len() == 1 && entries.iter().all(is_new)) {
            return Ok(());
        }
        let copy = self.part(LOG_COPY);
        fs::copy(&old, &copy).map_err(Error::file(&copy))?;
        fs::rename(&copy, log).map_err(Error::file(log))
    }

    /// Writes down when a run first found that the time of this copy is over, or
    /// takes that back.
    pub(crate) fn mark_due(&mut self, due: Option<Due>) -> Result<()> {
        self.record.due = due;
        self.save()
    }

    /// Deletes for good what is still kept.
    pub(crate) fn delete(&mut self) -> Result<()> {
        let beside = self
            .record
            .worktree
            .as_ref()
            .and_then(|worktree| worktree.beside.as_ref());
        if let Some(beside) = beside.map(Bytes::path) {
            let around = beside.parent().unwrap_or(&beside);
            if !exists(around) || (self.record.state == Stage::Kept && !exists(&beside)) {
                return Err(Error::Refused(format!(
                    "{} is not there, its disk may be missing",
                    quote(&beside)
                )));
            }
        }
        self.record.state = Stage::Deleting;
        self.save()?;
        if self.record.worktree.is_some() {
            delete(&self.files())?;
            delete(&self.admin())?;
        }
        self.forget()
    }

    /// Removes the record and lets git clean up the commits.
    pub(crate) fn forget(&self) -> Result<()> {
        let reference = self.reference();
        git::run(
            Place::Repository(&self.common),
            "update-ref",
            ["-d", &reference],
        )?;
        for kind in [BRANCH_LOG, LOG_COPY, RECORD] {
            let path = self.part(kind);
            match fs::remove_file(&path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(Error::file(path)(error));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// One of the things that are kept for an item.
fn part(common: &Path, run: &str, number: u64, kind: &str) -> PathBuf {
    common.join(FOLDER).join(format!("{run}.{number}.{kind}"))
}

/// What a repository keeps for undo.
#[derive(Debug, Default)]
pub(crate) struct Archive {
    /// Oldest first.
    pub(crate) kept: Vec<Kept>,
    /// Records that this version cannot read. What they stand for is left alone.
    pub(crate) unreadable: Vec<Unreadable>,
}

#[derive(Debug)]
pub(crate) struct Unreadable {
    /// The run that the name of the record tells.
    pub(crate) run: String,
    pub(crate) error: Error,
}

/// Reads every record of a repository. One that cannot be read hides no other.
pub(crate) fn read(common: &Path) -> Result<Archive> {
    let folder = common.join(FOLDER);
    let entries = match fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Archive::default()),
        Err(error) => return Err(Error::file(folder)(error)),
    };
    let mut archive = Archive::default();
    for entry in entries {
        let file = entry.map_err(Error::file(&folder))?.path();
        let name = file.file_name().and_then(OsStr::to_str).unwrap_or_default();
        let mut words = name.split('.');
        let (Some(run), Some(Ok(number)), Some(RECORD), None) = (
            words.next(),
            words.next().map(str::parse),
            words.next(),
            words.next(),
        ) else {
            continue;
        };
        match read_record(&file) {
            Ok(record) => archive.kept.push(Kept {
                common: common.to_owned(),
                run: run.to_owned(),
                number,
                has_taken_branch: false,
                held: Vec::new(),
                record,
            }),
            Err(error) => archive.unreadable.push(Unreadable {
                run: run.to_owned(),
                error,
            }),
        }
    }
    let order = |kept: &Kept| (kept.run.clone(), kept.number);
    archive.kept.sort_by_key(order);
    Ok(archive)
}

fn read_record(file: &Path) -> Result<Record> {
    #[derive(Deserialize)]
    struct Versioned {
        version: u32,
    }
    let wrong = |error| Error::file(file)(io::Error::other(error));
    let content = fs::read(file).map_err(Error::file(file))?;
    // The version comes first, because the rest may have another form.
    let Versioned { version } = serde_json::from_slice(&content).map_err(wrong)?;
    if version != VERSION {
        return Err(Error::Refused(format!(
            "{} was written by another version of treebroom",
            quote(file)
        )));
    }
    serde_json::from_slice(&content).map_err(wrong)
}

/// Whether git is removing objects that nothing leads to. It leaves this file
/// behind when it is killed, and does not believe it after half a day either.
pub(crate) fn is_being_collected(common: &Path) -> bool {
    const BELIEVED: Duration = Duration::from_hours(12);
    ["gc.pid", "objects/maintenance.lock"].iter().any(|file| {
        let modified = fs::metadata(common.join(file)).and_then(|file| file.modified());
        modified.is_ok_and(|time| time.elapsed().is_ok_and(|age| age < BELIEVED))
    })
}

/// Writes into the files of a worktree which directory git keeps for it.
fn point_to(files: &Path, admin: &Path) -> Result<()> {
    let dot = files.join(".git");
    let content = fs::read(&dot).map_err(Error::file(&dot))?;
    let old = Path::new(OsStr::from_bytes(content.trim_ascii_end()));
    let mut changed = old
        .with_file_name(admin.file_name().unwrap_or_default())
        .into_os_string();
    changed.push("\n");
    fs::write(&dot, changed.as_bytes()).map_err(Error::file(&dot))
}

/// Whether git keeps a worktree in this directory.
fn is_admin(directory: &Path) -> bool {
    exists(&directory.join("gitdir"))
}

/// Whether a directory holds nothing but directories.
fn is_empty(directory: &Path) -> bool {
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    entries.into_iter().all(|entry| {
        entry.is_ok_and(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_dir()) && is_empty(&entry.path())
        })
    })
}

/// Removes a directory that holds nothing but directories.
fn remove_empty(directory: &Path) {
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove_empty(&entry.path());
        }
    }
    // One with something in it stays, which is the point.
    _ = fs::remove_dir(directory);
}

/// The settings of one branch in the configuration of the repository. One
/// without a value means yes.
fn settings(common: &Path, branch: &OsStr) -> Result<Vec<(Bytes, Bytes)>> {
    let answer = git::run(
        Place::Repository(common),
        "config",
        ["--local", "-z", "--list"],
    )?;
    let mut section = git::joined("branch.", branch);
    section.push(".");
    let setting = |part: &[u8]| {
        let end = part.iter().position(|byte| *byte == b'\n');
        let (key, value) = match end {
            Some(end) => (&part[..end], &part[end + 1..]),
            None => (part, &b"true"[..]),
        };
        let variable = key.strip_prefix(section.as_bytes())?;
        (!variable.contains(&b'.')).then(|| {
            (
                Bytes::new(OsStr::from_bytes(key)),
                Bytes::new(OsStr::from_bytes(value)),
            )
        })
    };
    Ok(git::parts(&answer).filter_map(setting).collect())
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn private_parent(path: &Path) -> Result<()> {
    match path.parent() {
        Some(parent) => fs::create_dir_all(parent).map_err(Error::file(parent)),
        None => Ok(()),
    }
}

/// Deletes a directory with everything in it, also what is write protected.
pub(crate) fn delete(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {}
        result => return result.map_err(Error::file(path)),
    }
    let mut waiting = vec![path.to_owned()];
    while let Some(folder) = waiting.pop() {
        const OPEN: u32 = 0o700;
        fs::set_permissions(&folder, fs::Permissions::from_mode(OPEN))
            .map_err(Error::file(&folder))?;
        for entry in fs::read_dir(&folder)
            .map_err(Error::file(&folder))?
            .flatten()
        {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                waiting.push(entry.path());
            }
        }
    }
    fs::remove_dir_all(path).map_err(Error::file(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_is_named_after_its_time() {
        for (time, name) in [
            (0, "19700101-000000"),
            (951_782_400, "20000229-000000"),
            (1_703_980_799, "20231230-235959"),
            (1_798_761_600, "20270101-000000"),
            (4_107_542_400, "21000301-000000"),
        ] {
            assert_eq!(run_name(time), name);
        }
    }

    /// Between the two steps a program can be killed, and git then forgets what
    /// it keeps of a worktree without files.
    #[test]
    fn what_git_keeps_goes_first_and_comes_back_last() {
        let root = tempfile::tempdir().unwrap();
        let common = root.path().join("repo/.git");
        let home = root.path().join("work");
        fs::create_dir_all(common.join("worktrees/work")).unwrap();
        fs::create_dir(common.join(FOLDER)).unwrap();
        let mut kept = Kept {
            common: common.clone(),
            run: "run".to_owned(),
            number: 1,
            has_taken_branch: false,
            held: Vec::new(),
            record: Record {
                version: VERSION,
                time: 0,
                state: Stage::Removing,
                worktree: Some(KeptWorktree {
                    path: Bytes::new(&home),
                    name: Bytes::Text("work".to_owned()),
                    beside: None,
                    had_files: true,
                    builds: Vec::new(),
                }),
                branch: None,
                bytes: 0,
                due: None,
            },
        };
        // Without files the second step fails.
        assert!(kept.take_worktree().is_err());
        assert!(exists(&kept.admin()) && !exists(&common.join("worktrees/work")));
        // Without files nothing comes back at all.
        assert!(kept.restore().is_err());
        assert!(exists(&kept.admin()));
    }

    #[test]
    fn bytes_survive_the_record() {
        for name in [&b"plain"[..], b"\xff\x00x"] {
            let bytes = Bytes::new(OsStr::from_bytes(name));
            let text = serde_json::to_string(&bytes).unwrap();
            let back: Bytes = serde_json::from_str(&text).unwrap();
            assert_eq!(back.name().as_bytes(), name);
        }
    }

    #[test]
    fn deletes_what_is_write_protected() {
        let root = tempfile::tempdir().unwrap();
        let locked = root.path().join("a/b");
        fs::create_dir_all(&locked).unwrap();
        fs::write(locked.join("file"), "x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
        delete(&root.path().join("a")).unwrap();
        assert!(!exists(&root.path().join("a")));
        delete(&root.path().join("a")).unwrap();
    }
}
