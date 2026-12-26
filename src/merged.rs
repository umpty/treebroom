//! Proving that everything a commit brings is part of another branch.
//!
//! A merge that git knows is proven by the history. A squash or a rebase makes
//! new commits, so it is proven by content alone: there has to be one commit on
//! the base, made after the branch began, in which every file that the branch
//! changed is exactly as the branch left it, or contains the change of the
//! branch without a remainder.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;

use crate::error::{Error, Result};
use crate::git::{self, Git, Oid, Place, parts};
use crate::graph::Graph;
use crate::parallel;
use crate::repository::Base;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Merge {
    /// The base contains the commit itself.
    Contained {
        base: Base,
        /// Whether the base itself once pointed to it, as with a branch that
        /// has no commits yet.
        on_the_line: bool,
    },
    /// This commit of the base has all of the content.
    SameContent {
        base: Base,
        commit: Oid,
        /// Whether the base still has it like that.
        is_current: bool,
    },
    /// This commit of the base changes the same files, with another content.
    Resembles {
        base: Base,
        commit: Oid,
        differs: Vec<u8>,
        how: Comparison,
    },
    /// Something that is needed to compare is missing, as in a partial clone.
    Unknown {
        base: Base,
        why: String,
    },
    /// The commits undo each other, so there is no content to compare.
    Nothing,
    No,
}

/// What comparing a file of the base with that of the branch gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Comparison {
    Contained,
    Different,
    /// A partial clone lacks the content.
    Absent,
    TooLarge,
}

/// The content of a file, if it can be compared.
enum Content {
    Is(Vec<u8>),
    Not(Comparison),
}

impl Merge {
    fn rank(&self) -> u8 {
        match self {
            Self::Contained { .. } => 4,
            Self::SameContent { .. } => 3,
            Self::Resembles { .. } => 2,
            Self::No => 1,
            Self::Unknown { .. } | Self::Nothing => 0,
        }
    }
}

/// A file in a commit: its kind and its content.
#[derive(Debug, Clone, PartialEq, Eq)]
struct File {
    mode: Vec<u8>,
    oid: Oid,
}

type Changes = BTreeMap<Vec<u8>, (Option<File>, Option<File>)>;

/// What a commit changes since it left the base.
struct Work {
    tip: Oid,
    fork: Option<Oid>,
    changes: Changes,
}

/// Looks for every commit in every base. The best answer wins.
pub(crate) fn find(place: Place, bases: &[Base], tips: &[Oid]) -> Result<HashMap<Oid, Merge>> {
    let mut answers: HashMap<Oid, Merge> = HashMap::new();
    for base in independent(place, bases)? {
        let open: Vec<Oid> = tips
            .iter()
            .filter(|tip| answers.get(tip).is_none_or(|answer| answer.rank() < 3))
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        for (tip, answer) in open.iter().zip(find_each(place, base, &open)) {
            if answers
                .get(tip)
                .is_none_or(|known| known.rank() < answer.rank())
            {
                answers.insert(tip.clone(), answer);
            }
        }
    }
    Ok(answers)
}

/// Leaves out every base that another one contains.
fn independent<'a>(place: Place, bases: &'a [Base]) -> Result<Vec<&'a Base>> {
    if bases.len() < 2 {
        return Ok(bases.iter().collect());
    }
    let answer = Git::new(place, "merge-base")
        .args(["--independent"])
        .args(bases.iter().map(|base| &base.oid))
        .run()?;
    let first = |oid| bases.iter().find(|base| base.oid == oid);
    Ok(git::lines(&answer)
        .filter_map(Oid::parse)
        .filter_map(first)
        .collect())
}

/// Looks for all of them at once. When that fails, one of them may be to blame
/// for it, and the others still get an answer.
fn find_each(place: Place, base: &Base, tips: &[Oid]) -> Vec<Merge> {
    if let Ok(found) = find_in(place, base, tips) {
        return found;
    }
    parallel::map(tips, |tip| {
        let found = find_in(place, base, std::slice::from_ref(tip));
        found.map_or_else(
            |error| Merge::Unknown {
                base: base.clone(),
                why: error.to_string(),
            },
            |mut found| found.pop().unwrap_or(Merge::No),
        )
    })
}

fn find_in(place: Place, base: &Base, tips: &[Oid]) -> Result<Vec<Merge>> {
    let graph = Graph::read(place, tips, &[&base.oid], &[])?;
    let open: Vec<&Oid> = tips.iter().filter(|tip| graph.contains(tip)).collect();
    let line = if open.len() == tips.len() {
        HashSet::new()
    } else {
        first_parents(place, base)?
    };
    let work = work(place, base, &graph, &open)?;
    let history = History::read(place, base, &work)?;
    let found = parallel::map(&work, |work| history.find(place, base, work));
    let mut found: HashMap<&Oid, Merge> = work
        .iter()
        .map(|work| &work.tip)
        .zip(found.into_iter().collect::<Result<Vec<_>>>()?)
        .collect();
    let answer = |tip: &Oid| {
        found.remove(tip).unwrap_or_else(|| Merge::Contained {
            base: base.clone(),
            on_the_line: line.contains(tip),
        })
    };
    Ok(tips.iter().map(answer).collect())
}

/// The commits that the base itself pointed to.
fn first_parents(place: Place, base: &Base) -> Result<HashSet<Oid>> {
    let answer = Git::new(place, "rev-list")
        .args(["--first-parent"])
        .args([&base.oid])
        .run()?;
    Ok(git::lines(&answer).filter_map(Oid::parse).collect())
}

/// Finds out what every tip changes since it left the base. Git compares all of
/// them in one go, except those without a common history.
fn work(place: Place, base: &Base, graph: &Graph, tips: &[&Oid]) -> Result<Vec<Work>> {
    const FORM: [&str; 6] = [
        "-r",
        "-z",
        "--raw",
        "--no-abbrev",
        "--no-renames",
        "--ignore-submodules=none",
    ];
    let forks = parallel::map(tips, |tip| fork(place, base, graph, tip));
    let forks = forks.into_iter().collect::<Result<Vec<_>>>()?;
    // A commit with another one behind it is compared with that as its parent.
    let pairs = tips.iter().zip(&forks).filter_map(|(tip, fork)| {
        let fork = fork.as_ref()?;
        Some(format!("{} {}\n", tip.as_str(), fork.as_str()))
    });
    let mut changes: HashMap<Oid, Changes> = HashMap::new();
    let mut read = |answer: &[u8], first: Option<&Oid>| {
        let current = RefCell::new(first.cloned());
        let mut is_lost = false;
        read_raw(
            answer,
            |oid| _ = current.replace(Some(oid)),
            |path, before, after| match &*current.borrow() {
                Some(tip) => {
                    let changes = changes.entry(tip.clone()).or_default();
                    changes.insert(path.to_vec(), (before, after));
                }
                None => is_lost = true,
            },
        )?;
        if is_lost {
            return Err(Error::Answer {
                command: "diff-tree".to_owned(),
            });
        }
        Ok(())
    };
    let answer = Git::new(place, "diff-tree")
        .args(["--stdin"])
        .args(FORM)
        .input(pairs.collect::<String>())
        .run()?;
    read(&answer, None)?;
    for (tip, _) in tips.iter().zip(&forks).filter(|(_, fork)| fork.is_none()) {
        let answer = Git::new(place, "diff-tree")
            .args(FORM)
            .args([&empty_tree(place)?, *tip])
            .run()?;
        read(&answer, Some(tip))?;
    }
    let work = tips.iter().zip(forks).map(|(tip, fork)| Work {
        tip: (*tip).clone(),
        fork,
        changes: changes.remove(*tip).unwrap_or_default(),
    });
    Ok(work.collect())
}

/// The last commit that a tip shares with the base.
fn fork(place: Place, base: &Base, graph: &Graph, tip: &Oid) -> Result<Option<Oid>> {
    let forks: Vec<&Oid> = graph.forks(tip).into_iter().collect();
    if let [] | [_] = forks[..] {
        return Ok(forks.first().map(|fork| (*fork).clone()));
    }
    let output = Git::new(place, "merge-base")
        .args([&base.oid, tip])
        .output()?;
    match output.status.code() {
        Some(0) => Oid::from_answer("merge-base", &output.stdout).map(Some),
        Some(1) => Ok(None),
        _ => Err(Error::git("merge-base", &output.stderr, output.status)),
    }
}

fn empty_tree(place: Place) -> Result<Oid> {
    let answer = Git::new(place, "hash-object")
        .args(["-t", "tree", "--stdin"])
        .input("")
        .run()?;
    Oid::from_answer("hash-object", &answer)
}

/// Reads the raw form of a diff: `:mode mode oid oid status`, then the path.
fn read_raw(
    answer: &[u8],
    mut commit: impl FnMut(Oid),
    mut change: impl FnMut(&[u8], Option<File>, Option<File>),
) -> Result<()> {
    let wrong = || Error::Answer {
        command: "log --raw".to_owned(),
    };
    let file = |mode: &[u8], oid: &[u8]| {
        Oid::parse(oid)
            .filter(|_| mode != b"000000")
            .map(|oid| File {
                mode: mode.to_vec(),
                oid,
            })
    };
    let mut parts = parts(answer);
    while let Some(part) = parts.next() {
        let part = part.strip_prefix(b"\n").unwrap_or(part);
        if part.is_empty() {
            continue;
        }
        let Some(fields) = part.strip_prefix(b":") else {
            commit(Oid::parse(part).ok_or_else(wrong)?);
            continue;
        };
        let fields: Vec<&[u8]> = fields.split(|byte| *byte == b' ').collect();
        let [mode_before, mode_after, before, after, _] = fields[..] else {
            return Err(wrong());
        };
        let path = parts.next().ok_or_else(wrong)?;
        change(path, file(mode_before, before), file(mode_after, after));
    }
    Ok(())
}

/// A file at some point of the history.
enum Before<'a> {
    /// The history that was read does not touch it before that point.
    Unknown,
    Was(Option<&'a File>),
}

/// What the base did to the files that matter, commit by commit.
struct History {
    commits: Vec<Oid>,
    index: HashMap<Oid, usize>,
    files: HashMap<Vec<u8>, Vec<(usize, Option<File>)>>,
}

impl History {
    fn read(place: Place, base: &Base, work: &[Work]) -> Result<Self> {
        let mut history = Self {
            commits: Vec::new(),
            index: HashMap::new(),
            files: HashMap::new(),
        };
        let wanted: HashSet<&[u8]> = work
            .iter()
            .flat_map(|work| work.changes.keys().map(Vec::as_slice))
            .collect();
        if wanted.is_empty() {
            return Ok(history);
        }
        let start = oldest(place, work)?;
        let mut log = Git::new(place, "log")
            .args([
                "--first-parent",
                "-m",
                "--reverse",
                "--format=%H",
                "-z",
                "--raw",
            ])
            .args(["--no-abbrev", "--no-renames", "--ignore-submodules=none"])
            .args([&base.oid]);
        if let Some(start) = start {
            log = log.args([format!("^{}", start.as_str())]);
        }
        let answer = log.args(["--"]).run()?;
        let commits = RefCell::new(Vec::new());
        let files = &mut history.files;
        read_raw(
            &answer,
            |oid| commits.borrow_mut().push(oid),
            |path, _, after| {
                if wanted.contains(path) {
                    let index = commits.borrow().len() - 1;
                    files.entry(path.to_vec()).or_default().push((index, after));
                }
            },
        )?;
        history.commits = commits.into_inner();
        let numbered = history.commits.iter().cloned().enumerate();
        history.index = numbered.map(|(index, oid)| (oid, index)).collect();
        Ok(history)
    }

    /// The first commit of the base that came after the fork.
    fn after(&self, place: Place, fork: Option<&Oid>) -> Result<usize> {
        let Some(fork) = fork else {
            return Ok(0);
        };
        if let Some(index) = self.index.get(fork) {
            return Ok(index + 1);
        }
        let (mut low, mut high) = (0, self.commits.len());
        while low < high {
            let middle = usize::midpoint(low, high);
            let contained = Git::new(place, "merge-base")
                .args(["--is-ancestor"])
                .args([fork, &self.commits[middle]])
                .ask()?;
            if contained {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        Ok(low)
    }

    fn find(&self, place: Place, base: &Base, work: &Work) -> Result<Merge> {
        const MOST_ATTEMPTS: usize = 100;
        if work.changes.is_empty() {
            return Ok(Merge::Nothing);
        }
        let start = self.after(place, work.fork.as_ref())?;
        let mut touched: BTreeMap<usize, Vec<&[u8]>> = BTreeMap::new();
        for path in work.changes.keys() {
            let steps = self.files.get(path).into_iter().flatten();
            for (index, _) in steps.filter(|(index, _)| *index >= start) {
                touched.entry(*index).or_default().push(path);
            }
        }
        let mut open: HashMap<&[u8], Option<&File>> = HashMap::new();
        for (path, (before, after)) in &work.changes {
            let now = match self.at(path, start) {
                Before::Was(file) => file,
                Before::Unknown => before.as_ref(),
            };
            if now != after.as_ref() {
                open.insert(path, now);
            }
        }
        let mut attempts = 0;
        let mut resembles = None;
        for (index, paths) in &touched {
            for path in paths {
                let Before::Was(now) = self.at(path, index + 1) else {
                    continue;
                };
                if now == work.changes[*path].1.as_ref() {
                    open.remove(path);
                } else {
                    open.insert(path, now);
                }
            }
            let commit = &self.commits[*index];
            // A file that is as it was before cannot hold the change.
            if open
                .iter()
                .any(|(path, now)| *now == work.changes[*path].0.as_ref())
            {
                continue;
            }
            if attempts == MOST_ATTEMPTS {
                break;
            }
            attempts += 1;
            let differs = open
                .iter()
                .map(|(path, now)| Ok((path, self.compare(place, &work.changes[*path], *now)?)))
                .find(|compared: &Result<_>| !matches!(compared, Ok((_, Comparison::Contained))))
                .transpose()?;
            match differs {
                Some((path, how)) => {
                    if resembles.is_none() && paths.len() == work.changes.len() {
                        resembles = Some((commit.clone(), path.to_vec(), how));
                    }
                }
                None if self.is_so(place, commit, work, &open)? => {
                    return Ok(Merge::SameContent {
                        base: base.clone(),
                        commit: commit.clone(),
                        is_current: self.is_unchanged_since(*index, work),
                    });
                }
                None => {}
            }
        }
        Ok(
            resembles.map_or(Merge::No, |(commit, differs, how)| Merge::Resembles {
                base: base.clone(),
                commit,
                differs,
                how,
            }),
        )
    }

    /// Whether the files of the work are the same at the end of the history as in
    /// the commit with this number.
    fn is_unchanged_since(&self, index: usize, work: &Work) -> bool {
        let mut steps = work.changes.keys().filter_map(|path| self.files.get(path));
        steps.all(|steps| {
            let state = |step: Option<&(usize, Option<File>)>| step.map(|(_, file)| file.clone());
            let then = steps.iter().rfind(|(step, _)| *step <= index);
            state(then) == state(steps.last())
        })
    }

    /// The state of a file before the commit with this number.
    fn at(&self, path: &[u8], before: usize) -> Before<'_> {
        let steps = self.files.get(path).map_or_default(Vec::as_slice);
        let known = steps.partition_point(|(index, _)| *index < before);
        match known.checked_sub(1) {
            Some(last) => Before::Was(steps[last].1.as_ref()),
            None => Before::Unknown,
        }
    }

    /// Whether a file of the base contains a change without a remainder:
    /// merging the change into it again gives the same file.
    #[expect(clippy::unused_self, reason = "it belongs to the search")]
    fn compare(
        &self,
        place: Place,
        (before, after): &(Option<File>, Option<File>),
        now: Option<&File>,
    ) -> Result<Comparison> {
        const REGULAR: [&[u8]; 2] = [b"100644", b"100755"];
        let (Some(before), Some(after), Some(now)) = (before, after, now) else {
            return Ok(Comparison::Different);
        };
        let regular = |file: &File| REGULAR.contains(&file.mode.as_slice());
        if !(regular(before) && regular(after) && regular(now)) || now.mode != after.mode {
            return Ok(Comparison::Different);
        }
        let mut files = Vec::new();
        let mut contents = Vec::new();
        for file in [now, before, after] {
            let content = match content(place, &file.oid)? {
                Content::Is(content) => content,
                Content::Not(why) => return Ok(why),
            };
            let mut copy = tempfile::NamedTempFile::new().map_err(temporary)?;
            copy.write_all(&content).map_err(temporary)?;
            files.push(copy);
            contents.push(content);
        }
        let output = Git::new(place, "merge-file")
            .args(["-p", "-q", "--"])
            .args(files.iter().map(tempfile::NamedTempFile::path))
            .output()?;
        let is_contained = output.status.success() && output.stdout == contents[0];
        Ok(if is_contained {
            Comparison::Contained
        } else {
            Comparison::Different
        })
    }

    /// Looks the files up in the commit itself, so that a proof does not rest on
    /// how its history was read.
    #[expect(clippy::unused_self, reason = "it belongs to the search")]
    fn is_so(
        &self,
        place: Place,
        commit: &Oid,
        work: &Work,
        open: &HashMap<&[u8], Option<&File>>,
    ) -> Result<bool> {
        const AT_ONCE: usize = 500;
        let paths: Vec<&OsStr> = work
            .changes
            .keys()
            .map(|path| OsStr::from_bytes(path))
            .collect();
        let mut files = HashMap::new();
        for some in paths.chunks(AT_ONCE) {
            let answer = Git::new(place, "ls-tree")
                .args(["-z", "--full-tree"])
                .args([commit])
                .args(["--"])
                .args(some)
                .run()?;
            for line in parts(&answer) {
                let tab = line
                    .iter()
                    .position(|byte| *byte == b'\t')
                    .unwrap_or(line.len());
                let mut fields = line[..tab].split(|byte| *byte == b' ');
                let (Some(mode), Some(oid)) = (fields.next(), fields.nth(1).and_then(Oid::parse))
                else {
                    continue;
                };
                let path = line.get(tab + 1..).unwrap_or_default().to_vec();
                let mode = mode.to_vec();
                files.insert(path, File { mode, oid });
            }
        }
        Ok(work.changes.iter().all(|(path, (_, after))| {
            let expected = open.get(path.as_slice()).copied().unwrap_or(after.as_ref());
            // A directory in the place of a file says that the file is gone.
            let found = files.get(path).filter(|file| file.mode != b"040000");
            found == expected
        }))
    }
}

/// The content of a file that is small enough to compare line by line.
fn content(place: Place, oid: &Oid) -> Result<Content> {
    const LARGEST: u64 = 4 * 1024 * 1024;
    // A partial clone may not have it, and it is not fetched.
    let read = |kind: &str| -> Result<Option<Vec<u8>>> {
        let output = Git::new(place, "cat-file")
            .args([kind])
            .args([oid])
            .output()?;
        Ok(output.status.success().then_some(output.stdout))
    };
    let Some(size) = read("-s")? else {
        return Ok(Content::Not(Comparison::Absent));
    };
    let size = String::from_utf8_lossy(&size).trim().parse::<u64>();
    if !size.is_ok_and(|size| size <= LARGEST) {
        return Ok(Content::Not(Comparison::TooLarge));
    }
    let content = read("blob")?;
    Ok(content.map_or(Content::Not(Comparison::Absent), Content::Is))
}

fn temporary(source: std::io::Error) -> Error {
    Error::File {
        path: std::env::temp_dir(),
        source,
    }
}

/// A commit from which every fork can be reached, or nothing when only the
/// whole history will do.
fn oldest(place: Place, work: &[Work]) -> Result<Option<Oid>> {
    let mut forks = BTreeSet::new();
    for work in work.iter().filter(|work| !work.changes.is_empty()) {
        match &work.fork {
            Some(fork) => forks.insert(fork),
            None => return Ok(None),
        };
    }
    let output = Git::new(place, "merge-base")
        .args(["--octopus"])
        .args(forks)
        .output()?;
    Ok(Oid::from_answer("merge-base", &output.stdout).ok())
}
