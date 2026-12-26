//! Walking directories: what they cost, and what in them must not be missed.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// The space on disk of a set of files.
#[derive(Debug, Default, Clone)]
pub(crate) struct Space {
    bytes: u64,
    /// Files with several names: names in all, names seen, and bytes.
    linked: HashMap<(u64, u64), (u64, u64, u64)>,
}

impl Space {
    pub(crate) fn add(&mut self, metadata: &fs::Metadata) {
        const BLOCK: u64 = 512;
        let bytes = metadata.blocks() * BLOCK;
        if metadata.is_dir() || metadata.nlink() < 2 {
            self.bytes += bytes;
            return;
        }
        self.linked
            .entry((metadata.dev(), metadata.ino()))
            .or_insert((metadata.nlink(), 0, bytes))
            .1 += 1;
    }

    pub(crate) fn merge(&mut self, other: &Self) {
        self.bytes += other.bytes;
        for (file, (names, seen, bytes)) in &other.linked {
            self.linked.entry(*file).or_insert((*names, 0, *bytes)).1 += seen;
        }
    }

    /// What all of it takes, whoever else uses it.
    fn taken(&self) -> u64 {
        self.bytes + self.linked.values().map(|(_, _, bytes)| bytes).sum::<u64>()
    }

    /// What comes free when all of it goes. A file that also has a name
    /// elsewhere, as in the store of a package manager, stays.
    pub(crate) fn freed(&self) -> u64 {
        let gone = self
            .linked
            .values()
            .filter(|(names, seen, _)| seen >= names);
        self.bytes + gone.map(|(_, _, bytes)| bytes).sum::<u64>()
    }
}

/// What a walk found.
#[derive(Debug, Default)]
pub(crate) struct Walk {
    pub(crate) space: Space,
    /// Repositories of their own.
    pub(crate) repositories: Vec<PathBuf>,
    /// Places where another file system is mounted.
    pub(crate) mounts: Vec<PathBuf>,
    /// The topmost directories that this user may not empty.
    pub(crate) foreign: Vec<PathBuf>,
}

/// Whether a directory belongs to somebody else, so that nothing in it can be
/// deleted. Containers that run as root leave such directories behind.
pub(crate) fn is_foreign(metadata: &fs::Metadata) -> bool {
    let user = rustix::process::geteuid();
    metadata.is_dir() && !user.is_root() && metadata.uid() != user.as_raw()
}

/// Whether to look at every file, or only at the directories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sizes {
    Measured,
    Skipped,
}

/// Walks everything below a directory, except what is in `skip`.
/// Symbolic links are not followed.
pub(crate) fn walk(root: &Path, sizes: Sizes, skip: &HashSet<PathBuf>) -> Result<Walk> {
    let mut walk = Walk::default();
    let metadata = fs::symlink_metadata(root).map_err(Error::file(root))?;
    let device = metadata.dev();
    walk.space.add(&metadata);
    if is_foreign(&metadata) {
        walk.foreign.push(root.to_owned());
    }
    let mut waiting = vec![(root.to_owned(), is_foreign(&metadata))];
    while let Some((directory, is_in_foreign)) = waiting.pop() {
        let entries = fs::read_dir(&directory).map_err(Error::file(&directory))?;
        for entry in entries {
            let entry = entry.map_err(Error::file(&directory))?;
            let kind = entry.file_type().map_err(Error::file(&directory))?;
            if entry.file_name() == ".git" && directory != root {
                walk.repositories.push(directory.clone());
            }
            if !kind.is_dir() && sizes == Sizes::Skipped {
                continue;
            }
            let path = entry.path();
            if skip.contains(&path) {
                continue;
            }
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                // A program may be cleaning up its own files.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(Error::file(path)(error)),
            };
            if metadata.dev() != device {
                walk.mounts.push(path);
                continue;
            }
            walk.space.add(&metadata);
            if kind.is_dir() {
                let is_foreign = is_foreign(&metadata);
                if is_foreign && !is_in_foreign {
                    walk.foreign.push(path.clone());
                }
                waiting.push((path, is_foreign || is_in_foreign));
            }
        }
    }
    Ok(walk)
}

/// Whether everything below a directory takes at most this much space. It stops
/// looking as soon as it is more.
pub(crate) fn is_at_most(directory: &Path, limit: u64) -> Result<bool> {
    let mut space = Space::default();
    let mut waiting = vec![directory.to_owned()];
    while let Some(path) = waiting.pop() {
        for entry in fs::read_dir(&path).map_err(Error::file(&path))? {
            let entry = entry.map_err(Error::file(&path))?;
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            space.add(&metadata);
            if metadata.is_dir() {
                waiting.push(entry.path());
            }
        }
        if space.bytes > limit {
            return Ok(false);
        }
    }
    Ok(space.taken() <= limit)
}

/// The places below a directory where something is mounted, also a directory of
/// the same file system, which a walk cannot see.
pub(crate) fn mounts_below(directory: &Path) -> Vec<PathBuf> {
    let Ok(table) = fs::read("/proc/self/mountinfo") else {
        return Vec::new();
    };
    mounts(&table)
        .into_iter()
        .filter(|mount| mount.starts_with(directory))
        .collect()
}

/// Reads the fifth field of every line, in which some bytes are octal.
fn mounts(table: &[u8]) -> Vec<PathBuf> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let field = |line: &[u8]| {
        let field = line.split(|byte| *byte == b' ').nth(4)?;
        let mut path = Vec::with_capacity(field.len());
        let mut rest = field;
        while let Some((first, after)) = rest.split_first() {
            let code = after
                .get(..3)
                .filter(|_| *first == b'\\')
                .and_then(|digits| std::str::from_utf8(digits).ok())
                .and_then(|digits| u8::from_str_radix(digits, 8).ok());
            path.push(code.unwrap_or(*first));
            rest = if code.is_some() { &after[3..] } else { after };
        }
        Some(PathBuf::from(OsString::from_vec(path)))
    };
    crate::git::lines(table).filter_map(field).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_with_a_name_elsewhere_frees_nothing() {
        let root = tempfile::tempdir().unwrap();
        let inside = root.path().join("in");
        fs::create_dir(&inside).unwrap();
        fs::write(inside.join("a"), vec![7; 100_000]).unwrap();
        let alone = walk(&inside, Sizes::Measured, &HashSet::new())
            .unwrap()
            .space
            .freed();
        assert!(alone >= 100_000);
        fs::hard_link(inside.join("a"), inside.join("b")).unwrap();
        let twice = walk(&inside, Sizes::Measured, &HashSet::new())
            .unwrap()
            .space
            .freed();
        assert!((alone..alone + 100_000).contains(&twice));
        fs::hard_link(inside.join("a"), root.path().join("store")).unwrap();
        let shared = walk(&inside, Sizes::Measured, &HashSet::new())
            .unwrap()
            .space
            .freed();
        assert!(shared + 100_000 <= twice);
        let mut both = walk(&inside, Sizes::Measured, &HashSet::new())
            .unwrap()
            .space;
        both.add(&fs::symlink_metadata(root.path().join("store")).unwrap());
        assert_eq!(both.freed(), twice);
    }

    #[test]
    fn sees_repositories_but_not_its_own() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("a/b/.git")).unwrap();
        fs::create_dir(root.path().join(".git")).unwrap();
        for sizes in [Sizes::Measured, Sizes::Skipped] {
            let walk = walk(root.path(), sizes, &HashSet::new()).unwrap();
            assert_eq!(walk.repositories, [root.path().join("a/b")]);
        }
    }

    #[test]
    fn reads_the_table_of_mounts() {
        let table = b"36 35 98:0 /mnt /a\\040b\\134c rw - ext3 /dev/root rw\n1 2 3 / /x rw\n";
        assert_eq!(mounts(table), [Path::new("/a b\\c"), Path::new("/x")]);
    }
}
