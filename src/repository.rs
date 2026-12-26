//! What a repository holds: its worktrees, branches and stashes.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::discover::{self, Link};
use crate::error::{Error, Result};
use crate::git::{self, Git, Oid, Place, lines, parts};
use crate::reflog;
use crate::text::{one_line, quote};

const HEADS: &str = "refs/heads/";
const REMOTES: &str = "refs/remotes/";

/// Branches that live on after their content was merged.
const LONG_LIVED: [&str; 12] = [
    "main",
    "master",
    "trunk",
    "develop",
    "development",
    "dev",
    "staging",
    "production",
    "release",
    "release/*",
    "releases/*",
    "gh-pages",
];

/// Branches that others are merged into, next to the default one of a remote.
const MERGED_INTO: [&str; 6] = ["main", "master", "trunk", "develop", "development", "dev"];

/// What the user chose, on the command line.
#[derive(Debug, Clone, Default)]
pub(crate) struct Choices {
    pub(crate) bases: Vec<OsString>,
    pub(crate) keep: Vec<String>,
    pub(crate) disposable: Vec<String>,
    /// Whether what common tools make again may go as well.
    pub(crate) generated: bool,
}

#[derive(Debug)]
pub(crate) struct Repository {
    pub(crate) common: PathBuf,
    /// The files of the first worktree, unless the repository is bare.
    pub(crate) main: Option<PathBuf>,
    pub(crate) main_head: Head,
    pub(crate) worktrees: Vec<Linked>,
    pub(crate) branches: Vec<Branch>,
    pub(crate) bases: Vec<Base>,
    pub(crate) stashes: Vec<Stash>,
    /// Branches that a rebase or a bisect in progress goes back to.
    pub(crate) busy: HashSet<OsString>,
    pub(crate) config: Config,
    pub(crate) disposable: Vec<String>,
    /// Whether a record of an earlier run cannot be read, so that nobody knows
    /// what else belongs to it.
    pub(crate) has_unreadable_records: bool,
    /// Whether references are kept in tables instead of files.
    pub(crate) tables: bool,
    /// Whether files outside the worktrees set attributes.
    pub(crate) has_attributes: bool,
    /// When the remote branches were last brought up to date.
    pub(crate) fetched: Option<u64>,
    keep: Vec<String>,
    remote_branches: HashSet<Vec<u8>>,
}

/// A branch that finished work goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Base {
    pub(crate) name: OsString,
    pub(crate) oid: Oid,
    /// What git was asked for to find the commit.
    asked: OsString,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Head {
    Branch(OsString),
    Detached(Oid),
}

#[derive(Debug)]
pub(crate) struct Branch {
    pub(crate) name: OsString,
    pub(crate) oid: Oid,
    pub(crate) committed: u64,
    pub(crate) upstream: Upstream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Upstream {
    None,
    Present,
    Gone,
}

#[derive(Debug)]
pub(crate) struct Stash {
    /// The branch it was made on. None for a detached head.
    pub(crate) branch: Option<OsString>,
    pub(crate) parent: Option<Oid>,
}

/// A worktree that was added to a repository.
#[derive(Debug)]
pub(crate) struct Linked {
    /// The directory that git keeps for it in the repository.
    pub(crate) admin: PathBuf,
    /// Its files.
    pub(crate) path: PathBuf,
    pub(crate) state: State,
    pub(crate) head: Head,
    /// The reason that was given when it was locked, possibly empty.
    pub(crate) locked: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum State {
    Present,
    /// The directory is gone and the one around it is there.
    Missing,
    /// The directory around it is not there either: a disk may be missing.
    Unreachable,
    /// Something else is where the files should be.
    Replaced,
    /// The files are there and look for the repository where it was before.
    Unlinked(PathBuf),
    /// The files were moved by hand and still point here.
    Moved(PathBuf),
}

/// The configuration as git reads it, with names in the case git gives them.
#[derive(Debug, Default)]
pub(crate) struct Config(BTreeMap<Vec<u8>, Vec<Vec<u8>>>);

impl Config {
    fn read(common: &Path) -> Result<Self> {
        let answer = git::run(Place::Repository(common), "config", ["-z", "--list"])?;
        let mut config = Self::default();
        for part in parts(&answer) {
            let end = part.iter().position(|byte| *byte == b'\n');
            let (name, value) = part.split_at(end.unwrap_or(part.len()));
            let value = value.strip_prefix(b"\n").unwrap_or_default().to_vec();
            config.0.entry(name.to_vec()).or_default().push(value);
        }
        Ok(config)
    }

    pub(crate) fn last(&self, name: &str) -> Option<&OsStr> {
        let values = self.0.get(name.as_bytes())?;
        values.last().map(|value| OsStr::from_bytes(value))
    }

    fn all(&self, name: &str) -> impl Iterator<Item = &[u8]> {
        let values = self.0.get(name.as_bytes());
        values.into_iter().flatten().map(Vec::as_slice)
    }

    /// The names of the remotes.
    fn remotes(&self) -> impl Iterator<Item = &[u8]> {
        self.0.keys().filter_map(|key| {
            let rest = key.strip_prefix(b"remote.")?;
            rest.strip_suffix(b".fetch")
        })
    }

    /// The remotes that finished work goes to. What a colleague merged into a
    /// remote of their own says nothing about this repository.
    fn main_remotes(&self) -> Vec<&[u8]> {
        let chosen = self.last("checkout.defaultremote").map(OsStr::as_bytes);
        let names = [Some(&b"origin"[..]), Some(b"upstream"), chosen];
        let all: Vec<&[u8]> = self.remotes().collect();
        let main = all
            .iter()
            .copied()
            .filter(|remote| names.contains(&Some(remote)));
        match (main.collect::<Vec<_>>(), &all[..]) {
            (main, [only]) if main.is_empty() => vec![only],
            (main, _) => main,
        }
    }

    fn is_mirror(&self) -> bool {
        self.0.iter().any(|(key, values)| {
            key.starts_with(b"remote.")
                && key.ends_with(b".fetch")
                && values.iter().any(|value| value.ends_with(b":refs/*"))
        })
    }
}

impl Repository {
    /// Reads a repository. `seen` are the directories of worktrees that the
    /// search came across, which tells where a moved one is now.
    pub(crate) fn load(
        common: &Path,
        seen: &[(PathBuf, PathBuf)],
        choices: &Choices,
    ) -> Result<Self> {
        Self::check_owner(common)?;
        let place = Place::Repository(common);
        let config = Config::read(common)?;
        if fs::metadata(common.join("info/grafts")).is_ok_and(|file| file.len() > 0) {
            return Err(Error::Refused(format!(
                "{} is left alone, because info/grafts changes what its history looks like",
                quote(common)
            )));
        }
        if config.is_mirror() {
            return Err(Error::Refused(format!(
                "{} is left alone, because it mirrors another repository and every fetch would \
                 remove what is kept for undo",
                quote(common)
            )));
        }
        let tables = config
            .last("extensions.refstorage")
            .is_some_and(|kind| kind == "reftable");
        let bare = config
            .last("core.bare")
            .is_some_and(|value| value == "true");
        let main = main_files(common, bare, &config);
        let main_head = head(common, common)?;
        let mut worktrees = linked(common, seen)?;
        worktrees.sort_by(|one, other| one.path.cmp(&other.path));
        let mut busy = in_progress(common);
        for worktree in &worktrees {
            busy.extend(in_progress(&worktree.admin));
        }
        let mut repository = Self {
            common: common.to_owned(),
            main,
            main_head,
            worktrees,
            branches: Vec::new(),
            bases: Vec::new(),
            stashes: stashes(place)?,
            busy,
            disposable: disposable(choices, &config),
            has_unreadable_records: false,
            keep: patterns(&choices.keep, &config, "treebroom.keep"),
            tables,
            has_attributes: has_attributes(common),
            fetched: modified(&common.join("FETCH_HEAD")),
            config,
            remote_branches: HashSet::new(),
        };
        repository.read_branches()?;
        repository.choose_bases(choices)?;
        Ok(repository)
    }

    /// Without a repository named, git refuses one that belongs to somebody
    /// else, whose settings could run any program.
    pub(crate) fn check_owner(common: &Path) -> Result<()> {
        // The exceptions of the user name the files, not what git keeps.
        let files = common.parent().filter(|_| common.ends_with(".git"));
        let place = Place::Directory(files.unwrap_or(common));
        git::run(place, "rev-parse", ["--git-common-dir"]).map(drop)
    }

    pub(crate) fn place(&self) -> Place<'_> {
        Place::Repository(&self.common)
    }

    /// The directory by which people know the repository.
    pub(crate) fn directory(&self) -> &Path {
        self.main.as_deref().unwrap_or(&self.common)
    }

    pub(crate) fn branch(&self, name: &OsStr) -> Option<&Branch> {
        self.branches.iter().find(|branch| branch.name == name)
    }

    /// Whether a branch stays even when all of it was merged.
    pub(crate) fn is_long_lived(&self, name: &OsStr) -> bool {
        self.bases.iter().any(|base| {
            base.name == name
                || self.config.remotes().any(|remote| {
                    let rest = base.name.as_bytes().strip_prefix(remote);
                    rest.and_then(|rest| rest.strip_prefix(b"/")) == Some(name.as_bytes())
                })
        }) || LONG_LIVED.iter().any(|pattern| fits(pattern, name))
            || self.keep.iter().any(|pattern| fits(pattern, name))
    }

    pub(crate) fn has_remote(&self) -> bool {
        !self.remote_branches.is_empty()
    }

    fn read_branches(&mut self) -> Result<()> {
        let answer = git::run(
            self.place(),
            "for-each-ref",
            [
                "--format=%(refname)%00%(objectname)%00%(symref)%00%(committerdate:unix)%00%(upstream)",
                "refs/heads",
                "refs/remotes",
            ],
        )?;
        let mut upstreams = Vec::new();
        for line in lines(&answer) {
            let fields: Vec<&[u8]> = line.split(|byte| *byte == 0).collect();
            let [name, oid, target, date, upstream] = fields[..] else {
                return Err(Error::Answer {
                    command: "for-each-ref".to_owned(),
                });
            };
            if name.starts_with(REMOTES.as_bytes()) {
                self.remote_branches.insert(name.to_vec());
                continue;
            }
            let (Some(name), Some(oid)) = (name.strip_prefix(HEADS.as_bytes()), Oid::parse(oid))
            else {
                continue;
            };
            // Another name for a branch: deleting it could hit the branch.
            if !target.is_empty() {
                continue;
            }
            upstreams.push(upstream.to_vec());
            self.branches.push(Branch {
                name: OsString::from_vec(name.to_vec()),
                oid,
                committed: number(date),
                upstream: Upstream::None,
            });
        }
        for (branch, upstream) in self.branches.iter_mut().zip(upstreams) {
            // An upstream that is a local branch has no place on a remote.
            if upstream.starts_with(REMOTES.as_bytes()) {
                branch.upstream = if self.remote_branches.contains(&upstream) {
                    Upstream::Present
                } else {
                    Upstream::Gone
                };
            }
        }
        Ok(())
    }

    fn choose_bases(&mut self, choices: &Choices) -> Result<()> {
        let mut asked: Vec<OsString> = choices.bases.clone();
        if asked.is_empty() {
            let configured = self.config.all("treebroom.base");
            asked.extend(configured.map(|name| OsString::from_vec(name.to_vec())));
        }
        let mut names = Vec::new();
        if asked.is_empty() {
            let default = self.config.last("init.defaultbranch").map(OsStr::to_owned);
            let common_names = MERGED_INTO.iter().map(OsString::from).chain(default);
            let common_names: Vec<OsString> = common_names.collect();
            for remote in self.config.main_remotes() {
                let remote = OsStr::from_bytes(remote);
                let mut head = OsString::from(remote);
                head.push("/HEAD");
                names.push(head);
                names.extend(common_names.iter().map(|name| {
                    let mut full = OsString::from(remote);
                    full.push("/");
                    full.push(name);
                    full
                }));
            }
            names.retain(|name| {
                let full = git::joined(REMOTES, name);
                self.remote_branches.contains(full.as_bytes())
            });
            names.extend(
                common_names
                    .into_iter()
                    .filter(|name| self.branch(name).is_some()),
            );
        } else {
            names.clone_from(&asked);
        }
        for name in names {
            let Some(found) = self.resolve(&name)? else {
                continue;
            };
            let is_known = |base: &Base| base.oid == found.oid && base.name == found.name;
            if !self.bases.iter().any(is_known) {
                self.bases.push(found);
            }
        }
        if self.bases.is_empty() && !asked.is_empty() {
            let names: Vec<String> = asked.iter().map(quote).collect();
            return Err(Error::Refused(format!(
                "{} has no branch {}",
                quote(self.directory()),
                names.join(" or ")
            )));
        }
        Ok(())
    }

    /// The commit of a base, and its own name instead of that of a HEAD.
    fn resolve(&self, name: &OsStr) -> Result<Option<Base>> {
        let mut full = name.to_owned();
        for start in [HEADS, REMOTES] {
            let candidate = git::joined(start, name);
            let is_known = if start == HEADS {
                self.branch(name).is_some()
            } else {
                self.remote_branches.contains(candidate.as_bytes())
            };
            if is_known {
                full = candidate;
                break;
            }
        }
        let mut target = full.clone();
        target.push("^{commit}");
        let output = Git::new(self.place(), "rev-parse")
            .args(["--verify", "--quiet", "--end-of-options"])
            .args([&target])
            .output()?;
        if !output.status.success() {
            return Ok(None);
        }
        let oid = Oid::from_answer("rev-parse", &output.stdout)?;
        let symbolic = Git::new(self.place(), "symbolic-ref")
            .args(["--quiet"])
            .args([&full])
            .output()?;
        let real = git::path(&symbolic.stdout).into_os_string();
        let name = match real.as_bytes().strip_prefix(REMOTES.as_bytes()) {
            Some(real) if symbolic.status.success() => OsString::from_vec(real.to_vec()),
            _ => name.to_owned(),
        };
        Ok(Some(Base {
            name,
            oid,
            asked: target,
        }))
    }

    /// Whether every base still contains what it contained when the repository
    /// was read. What was merged into it then may be gone otherwise.
    pub(crate) fn bases_stand(&self) -> Result<bool> {
        for base in &self.bases {
            let output = Git::new(self.place(), "rev-parse")
                .args(["--verify", "--quiet", "--end-of-options"])
                .args([&base.asked])
                .output()?;
            let Ok(now) = Oid::from_answer("rev-parse", &output.stdout) else {
                return Ok(false);
            };
            let stands = now == base.oid
                || Git::new(self.place(), "merge-base")
                    .args(["--is-ancestor"])
                    .args([&base.oid, &now])
                    .ask()?;
            if !stands {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The last thing that happened to a branch.
    pub(crate) fn log(&self, branch: &OsStr) -> Result<Vec<reflog::Entry>> {
        let name = git::joined(HEADS, branch);
        if self.tables {
            return reflog::ask(self.place(), &name);
        }
        reflog::read(&self.common.join("logs").join(name))
    }

    /// The same, in the form in which git writes it into a file.
    pub(crate) fn log_as_file(&self, branch: &OsStr) -> Result<Vec<u8>> {
        let name = git::joined(HEADS, branch);
        if self.tables {
            return reflog::as_file(self.place(), &name);
        }
        let file = self.common.join("logs").join(name);
        match fs::read(&file) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            result => result.map_err(Error::file(file)),
        }
    }
}

/// The places next to `.gitattributes` where git looks for attributes. A git
/// that is too old to name them may use any.
fn has_attributes(common: &Path) -> bool {
    let is_missing = |variable: &str| {
        let answer = git::run(Place::Repository(common), "var", [variable]);
        answer.is_ok_and(|path| !git::path(&path).exists())
    };
    let has_none = ["GIT_ATTR_SYSTEM", "GIT_ATTR_GLOBAL"]
        .into_iter()
        .all(is_missing);
    !has_none || common.join("info/attributes").exists()
}

/// What common tools make again, although nothing in it says so.
const GENERATED: [&str; 11] = [
    "dist",
    "coverage",
    ".turbo",
    ".nuxt",
    ".angular",
    ".parcel-cache",
    ".pytest_cache",
    ".terraform",
    "*.tsbuildinfo",
    ".eslintcache",
    "logs",
];

fn disposable(choices: &Choices, config: &Config) -> Vec<String> {
    let mut all = patterns(&choices.disposable, config, "treebroom.disposable");
    let configured = config.last("treebroom.generated");
    // Git takes a setting without a value for yes.
    let is_yes = |value: &OsStr| {
        let value = value.to_ascii_lowercase();
        ["", "true", "yes", "on", "1"]
            .iter()
            .any(|yes| value == *yes)
    };
    if choices.generated || configured.is_some_and(is_yes) {
        all.extend(GENERATED.map(str::to_owned));
    }
    all
}

fn patterns(chosen: &[String], config: &Config, name: &str) -> Vec<String> {
    let configured = config
        .all(name)
        .map(|value| String::from_utf8_lossy(value).into_owned());
    chosen.iter().cloned().chain(configured).collect()
}

/// Whether a name fits a pattern in which a star stands for anything.
pub(crate) fn fits(pattern: &str, name: &OsStr) -> bool {
    let mut parts = pattern.as_bytes().split(|byte| *byte == b'*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = name.as_bytes().strip_prefix(first) else {
        return false;
    };
    let mut parts: Vec<&[u8]> = parts.collect();
    let Some(last) = parts.pop() else {
        return rest.is_empty();
    };
    for part in parts.into_iter().filter(|part| !part.is_empty()) {
        match rest.windows(part.len()).position(|window| window == part) {
            Some(start) => rest = &rest[start + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

fn number(text: &[u8]) -> u64 {
    std::str::from_utf8(text)
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or_default()
}

/// When a file was last written, in seconds since 1970.
pub(crate) fn modified(path: &Path) -> Option<u64> {
    let time = fs::symlink_metadata(path).ok()?.modified().ok()?;
    Some(seconds(time))
}

pub(crate) fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn main_files(common: &Path, bare: bool, config: &Config) -> Option<PathBuf> {
    if let Some(path) = config.last("core.worktree") {
        return fs::canonicalize(common.join(path)).ok();
    }
    if bare || common.file_name()? != ".git" {
        return None;
    }
    common.parent().map(Path::to_owned)
}

/// Reads the HEAD of a repository or of one of its worktrees.
pub(crate) fn head(common: &Path, admin: &Path) -> Result<Head> {
    let content = discover::read_small(&admin.join("HEAD"))?;
    let content = content.strip_suffix(b"\n").unwrap_or(&content);
    let name = content.strip_prefix(b"ref: ").map(<[u8]>::trim_ascii);
    match name.and_then(|name| name.strip_prefix(HEADS.as_bytes())) {
        // This is what git writes when the real one is in a table.
        Some(b".invalid") => ask_for_head(common, admin),
        Some(name) => Ok(Head::Branch(OsString::from_vec(name.to_vec()))),
        None => Oid::parse(content.trim_ascii())
            .map(Head::Detached)
            .ok_or_else(|| Error::Refused(format!("{} cannot be read", quote(admin.join("HEAD"))))),
    }
}

fn ask_for_head(common: &Path, admin: &Path) -> Result<Head> {
    let ask = |name: &str| Git::new(Place::Repository(admin), name).env("GIT_COMMON_DIR", common);
    let output = ask("symbolic-ref").args(["--quiet", "HEAD"]).output()?;
    let name = git::path(&output.stdout).into_os_string();
    if let Some(name) = name.as_bytes().strip_prefix(HEADS.as_bytes()) {
        return Ok(Head::Branch(OsString::from_vec(name.to_vec())));
    }
    let answer = ask("rev-parse").args(["--verify", "HEAD"]).run()?;
    Oid::from_answer("rev-parse", &answer).map(Head::Detached)
}

/// Whether this user may add, rename and remove what lies in a directory.
pub(crate) fn is_writable(directory: &Path) -> bool {
    let wanted = rustix::fs::Access::WRITE_OK | rustix::fs::Access::EXEC_OK;
    rustix::fs::access(directory, wanted).is_ok()
}

/// The branches that a worktree works on right now, except the one that git
/// keeps in the directory `but`.
pub(crate) fn checked_out(common: &Path, but: Option<&Path>) -> Result<HashSet<OsString>> {
    let mut admins = vec![common.to_owned()];
    match fs::read_dir(common.join("worktrees")) {
        Ok(entries) => {
            let entries = entries.flatten().map(|entry| entry.path());
            // Anything else in there is no worktree.
            admins.extend(entries.filter(|admin| admin.join("gitdir").exists()));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(Error::file(common.join("worktrees"))(error)),
    }
    let mut names = HashSet::new();
    for admin in admins.iter().filter(|admin| Some(admin.as_path()) != but) {
        if let Head::Branch(name) = head(common, admin)? {
            names.insert(name);
        }
    }
    Ok(names)
}

fn linked(common: &Path, seen: &[(PathBuf, PathBuf)]) -> Result<Vec<Linked>> {
    let directory = common.join("worktrees");
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(Error::file(directory)(error)),
    };
    let mut worktrees = Vec::new();
    for entry in entries {
        let admin = entry.map_err(Error::file(&directory))?.path();
        let file = admin.join("gitdir");
        if !file.exists() {
            continue;
        }
        let dot = admin.join(git::path(&discover::read_small(&file)?));
        let path = dot.parent().unwrap_or(&dot).to_owned();
        let path = fs::canonicalize(&path).unwrap_or(path);
        let locked = discover::read_small(&admin.join("locked")).ok();
        worktrees.push(Linked {
            state: state(&admin, &path, seen)?,
            head: head(common, &admin)?,
            locked: locked.map(|reason| one_line(String::from_utf8_lossy(&reason).trim())),
            admin,
            path,
        });
    }
    Ok(worktrees)
}

fn state(admin: &Path, path: &Path, seen: &[(PathBuf, PathBuf)]) -> Result<State> {
    const MOUNTED_IN: [&str; 4] = ["/Volumes", "/media", "/mnt", "/run/media"];
    let points_here =
        |link: &Link| matches!(link, Link::Worktree { admin: found, .. } if found == admin);
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            let link = discover::link(path)?;
            return Ok(match link {
                Some(link) if points_here(&link) => State::Present,
                Some(Link::Orphan(target)) if target.file_name() == admin.file_name() => {
                    State::Unlinked(target)
                }
                _ => State::Replaced,
            });
        }
        Ok(_) => return Ok(State::Replaced),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) if error.kind() == io::ErrorKind::NotADirectory => {}
        Err(error) => return Err(Error::file(path)(error)),
    }
    if let Some((_, moved)) = seen.iter().find(|(found, _)| found == admin) {
        return Ok(State::Moved(moved.clone()));
    }
    let around = path.parent().unwrap_or(path);
    let on_a_disk = MOUNTED_IN.iter().any(|root| {
        around
            .strip_prefix(root)
            .is_ok_and(|rest| rest.components().count() < 2)
    });
    Ok(if around.is_dir() && !on_a_disk {
        State::Missing
    } else {
        State::Unreachable
    })
}

/// The branches that a rebase or a bisect will move or go back to.
fn in_progress(admin: &Path) -> HashSet<OsString> {
    let mut names = HashSet::new();
    for file in [
        "rebase-merge/head-name",
        "rebase-apply/head-name",
        "BISECT_START",
        "rebase-merge/update-refs",
    ] {
        let content = fs::read(admin.join(file)).unwrap_or_default();
        for line in lines(&content) {
            let name = line.strip_prefix(HEADS.as_bytes()).unwrap_or(line);
            names.insert(OsString::from_vec(name.to_vec()));
        }
    }
    names
}

fn stashes(place: Place) -> Result<Vec<Stash>> {
    let known = Git::new(place, "rev-parse")
        .args(["--verify", "--quiet", "refs/stash"])
        .ask()?;
    if !known {
        return Ok(Vec::new());
    }
    let answer = git::run(
        place,
        "log",
        ["-g", "--format=%P%x00%s", "refs/stash", "--"],
    )?;
    let stash = |line: &[u8]| {
        let mut fields = line.splitn(2, |byte| *byte == 0);
        let parent = fields.next()?.split(|byte| *byte == b' ').next()?;
        let subject = fields.next()?;
        let rest = subject
            .strip_prefix(b"WIP on ")
            .or_else(|| subject.strip_prefix(b"On "))?;
        let end = rest.windows(2).position(|window| window == b": ")?;
        let branch = Some(&rest[..end]).filter(|name| *name != b"(no branch)");
        Some(Stash {
            branch: branch.map(|name| OsString::from_vec(name.to_vec())),
            parent: Oid::parse(parent),
        })
    };
    Ok(lines(&answer).filter_map(stash).collect())
}

/// The worktrees that a search saw, by the directory git keeps for them.
pub(crate) fn by_admin(
    worktrees: &std::collections::BTreeSet<PathBuf>,
) -> HashMap<PathBuf, Vec<(PathBuf, PathBuf)>> {
    let mut known: HashMap<PathBuf, Vec<_>> = HashMap::new();
    for path in worktrees {
        if let Ok(Some(Link::Worktree { admin, common })) = discover::link(path) {
            known.entry(common).or_default().push((admin, path.clone()));
        }
    }
    known
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_star_stands_for_anything() {
        for (pattern, name, fit) in [
            ("release/*", "release/1.0", true),
            ("release/*", "release", false),
            ("*.log", "a/b.log", true),
            ("a*b*c", "aXbYc", true),
            ("a*b*c", "ac", false),
            ("a*a", "a", false),
            ("dist", "dist", true),
            ("dist", "dist2", false),
            ("*", "", true),
        ] {
            assert_eq!(fits(pattern, OsStr::new(name)), fit, "{pattern} {name}");
        }
    }
}
