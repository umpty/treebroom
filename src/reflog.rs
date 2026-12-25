//! What a branch or a HEAD pointed to before.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;

use crate::error::{Error, Result};
use crate::git::{Git, Oid, Place, lines};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) old: Option<Oid>,
    pub(crate) new: Oid,
    pub(crate) time: u64,
    pub(crate) message: Vec<u8>,
}

impl Entry {
    fn parse(line: &[u8]) -> Option<Self> {
        let tab = line.iter().position(|byte| *byte == b'\t');
        let (head, message) = line.split_at(tab.unwrap_or(line.len()));
        let mut words = head.splitn(3, |byte| *byte == b' ');
        let old = Oid::parse(words.next()?)?;
        let new = Oid::parse(words.next()?)?;
        let time = words.next()?.rsplit(|byte| *byte == b' ').nth(1)?;
        Some(Self {
            old: Some(old).filter(|oid| !oid.is_null()),
            new,
            time: std::str::from_utf8(time).ok()?.parse().unwrap_or_default(),
            message: message.strip_prefix(b"\t").unwrap_or_default().to_vec(),
        })
    }

    /// Whether this step made a commit, instead of moving to one that existed.
    pub(crate) fn made_a_commit(&self) -> bool {
        ["commit", "cherry-pick", "revert", "am"]
            .iter()
            .any(|step| self.message.starts_with(step.as_bytes()))
    }

    /// The commit that was left by going from a detached head to something else.
    pub(crate) fn left_behind(&self) -> Option<Oid> {
        let from = self.message.strip_prefix(b"checkout: moving from ")?;
        Oid::parse(from.split(|byte| *byte == b' ').next()?)
    }
}

/// Reads a log that git keeps as a file, oldest entry first.
pub(crate) fn read(path: &Path) -> Result<Vec<Entry>> {
    match fs::read(path) {
        Ok(content) => Ok(lines(&content).filter_map(Entry::parse).collect()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(Error::file(path)(error)),
    }
}

/// Asks git for a log that is kept in tables, oldest entry first.
pub(crate) fn ask(place: Place, reference: &OsStr) -> Result<Vec<Entry>> {
    let answer = Git::new(place, "log")
        .args([
            "-g",
            "--date=unix",
            "--format=%H %gd%x09%gs",
            "--end-of-options",
        ])
        .args([reference])
        .output()?;
    if !answer.status.success() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<Entry> = lines(&answer.stdout)
        .filter_map(|line| {
            let (new, rest) = line.split_at_checked(line.iter().position(|byte| *byte == b' ')?)?;
            let tab = rest.iter().position(|byte| *byte == b'\t')?;
            let (selector, message) = rest.split_at(tab);
            let start = selector.iter().rposition(|byte| *byte == b'{')? + 1;
            let time = selector.get(start..selector.len().checked_sub(1)?)?;
            Some(Entry {
                old: None,
                new: Oid::parse(new)?,
                time: std::str::from_utf8(time).ok()?.parse().ok()?,
                message: message[1..].to_vec(),
            })
        })
        .collect();
    entries.reverse();
    for index in 1..entries.len() {
        entries[index].old = Some(entries[index - 1].new.clone());
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn reads_a_line_of_git() {
        let line = format!(
            "{} {A} A B <a@b> 1700000000 +0100\tcommit (initial): x",
            "0".repeat(40)
        );
        let entry = Entry::parse(line.as_bytes()).unwrap();
        assert_eq!((entry.old.clone(), entry.time), (None, 1_700_000_000));
        assert!(entry.made_a_commit());
        assert_eq!(entry.left_behind(), None);
        assert!(Entry::parse(b"garbage").is_none());
        assert!(Entry::parse(format!("{A} {A}").as_bytes()).is_none());
    }

    #[test]
    fn sees_a_detached_head_that_was_left() {
        let entry = |message: &str| Entry {
            old: None,
            new: Oid::parse(A.as_bytes()).unwrap(),
            time: 0,
            message: message.into(),
        };
        let left = entry(&format!("checkout: moving from {A} to main"));
        assert_eq!(left.left_behind().unwrap().as_str(), A);
        assert_eq!(entry("checkout: moving from main to x").left_behind(), None);
        assert!(!entry("branch: Created from HEAD").made_a_commit());
    }
}
