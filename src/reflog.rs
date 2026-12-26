//! What a branch or a HEAD pointed to before.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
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

/// One line of a log with everything that it takes to write it again.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Step<'a> {
    pub(crate) new: Oid,
    pub(crate) name: &'a OsStr,
    pub(crate) mail: &'a OsStr,
    pub(crate) date: &'a OsStr,
    pub(crate) message: &'a OsStr,
}

impl<'a> Step<'a> {
    pub(crate) fn parse(line: &'a [u8]) -> Option<Self> {
        let tab = line.iter().position(|byte| *byte == b'\t');
        let (head, message) = line.split_at(tab.unwrap_or(line.len()));
        let new = head
            .split(|byte| *byte == b' ')
            .nth(1)
            .and_then(Oid::parse)?;
        let person = head.get(2 * new.as_str().len() + 2..)?;
        let open = person.iter().rposition(|byte| *byte == b'<')?;
        let close = person.iter().rposition(|byte| *byte == b'>')?;
        let name = person[..open].trim_ascii();
        Some(Self {
            new,
            // Git refuses to write an entry of nobody.
            name: OsStr::from_bytes(if name.is_empty() { b"unknown" } else { name }),
            mail: OsStr::from_bytes(person.get(open + 1..close)?),
            date: OsStr::from_bytes(person[close + 1..].trim_ascii()),
            message: OsStr::from_bytes(message.strip_prefix(b"\t").unwrap_or_default()),
        })
    }
}

/// Gives the log of a reference in the form of a file, wherever git keeps it.
pub(crate) fn as_file(place: Place, reference: &OsStr) -> Result<Vec<u8>> {
    let answer = Git::new(place, "log")
        .args([
            "-g",
            "--date=raw",
            "--format=%H%x00%gn%x00%ge%x00%gd%x00%gs",
        ])
        .args(["--end-of-options"])
        .args([reference])
        .output()?;
    if !answer.status.success() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<Vec<&[u8]>> = lines(&answer.stdout)
        .map(|line| line.split(|byte| *byte == 0).collect())
        .collect();
    entries.reverse();
    let mut file = Vec::new();
    let mut old: Option<&[u8]> = None;
    for entry in &entries {
        let [new, name, mail, selector, message] = entry[..] else {
            continue;
        };
        let start = selector.iter().rposition(|byte| *byte == b'{');
        let date = selector.get(start.map_or(0, |start| start + 1)..selector.len() - 1);
        let nothing = vec![b'0'; new.len()];
        file.extend([old.unwrap_or(&nothing), b" ", new, b" ", name].concat());
        file.extend(
            [
                b" <",
                mail,
                b"> ",
                date.unwrap_or_default(),
                b"\t",
                message,
                b"\n",
            ]
            .concat(),
        );
        old = Some(new);
    }
    Ok(file)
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
    fn reads_who_and_when() {
        let line = format!("{A} {A} A <B> C <a@b> 1700000000 +0100\tcommit: x\ty");
        let step = Step::parse(line.as_bytes()).unwrap();
        assert_eq!(
            (step.name.to_str(), step.mail.to_str()),
            (Some("A <B> C"), Some("a@b"))
        );
        assert_eq!(step.date, "1700000000 +0100");
        assert_eq!(step.message, "commit: x\ty");
        let line = format!("{A} {A} <> 1 +0000");
        assert_eq!(Step::parse(line.as_bytes()).unwrap().name, "unknown");
        assert_eq!(Step::parse(b"x"), None);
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
