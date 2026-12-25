//! Seeing which directories running programs are using.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::text::quote;

/// The programs that run now, as far as this user may see them.
#[derive(Debug, Default)]
pub(crate) struct Processes {
    running: Vec<Process>,
    /// Where this program was started, which is where the user is.
    here: Option<PathBuf>,
    /// Why nothing is known, when nothing is.
    pub(crate) unknown: Option<String>,
}

#[derive(Debug, Default)]
struct Process {
    id: u32,
    parent: u32,
    name: OsString,
    /// Its directory and the files it has open.
    open: Vec<PathBuf>,
    /// The words it was started with.
    arguments: Vec<u8>,
}

impl Processes {
    pub(crate) fn look() -> Self {
        let looked = if cfg!(target_os = "linux") {
            from_proc()
        } else {
            from_lsof()
        };
        let here = std::env::current_dir().ok();
        match looked {
            Ok(running) => Self {
                here,
                running: others(running),
                unknown: None,
            },
            Err(message) => Self {
                here,
                running: Vec::new(),
                unknown: Some(message),
            },
        }
    }

    /// The first program that works in a directory or was started with a path
    /// in it.
    pub(crate) fn using(&self, directory: &Path) -> Option<String> {
        if self
            .here
            .as_ref()
            .is_some_and(|here| here.starts_with(directory))
        {
            return Some("this command".to_owned());
        }
        let user = self.running.iter().find(|process| {
            process.open.iter().any(|path| path.starts_with(directory))
                || names(&process.arguments, directory.as_os_str().as_bytes())
        })?;
        Some(format!("{} ({})", quote(&user.name), user.id))
    }
}

/// Leaves out this program with the ones it started, and the services of macOS
/// that read every new file for a moment.
fn others(mut running: Vec<Process>) -> Vec<Process> {
    const INDEXERS: [&str; 6] = [
        "mds",
        "mds_stores",
        "mdworker",
        "mdworker_shared",
        "fseventsd",
        "backupd",
    ];
    let mut own = HashSet::from([std::process::id()]);
    loop {
        let known = own.len();
        let started = running
            .iter()
            .filter(|process| own.contains(&process.parent));
        let started: Vec<u32> = started.map(|process| process.id).collect();
        own.extend(started);
        if own.len() == known {
            break;
        }
    }
    let is_indexer =
        |name: &OsStr| cfg!(target_os = "macos") && INDEXERS.iter().any(|known| name == *known);
    running.retain(|process| !own.contains(&process.id) && !is_indexer(&process.name));
    running
}

/// Whether the words of a command contain a path or something below it.
fn names(arguments: &[u8], path: &[u8]) -> bool {
    let ends = |byte: Option<&u8>| byte.is_none_or(|byte| b"/\0 \t\n'\":,;".contains(byte));
    arguments
        .windows(path.len().max(1))
        .enumerate()
        .any(|(start, window)| window == path && ends(arguments.get(start + path.len())))
}

/// This program and those that started it: their words name the paths to clean.
fn own(parents: impl Fn(u32) -> Option<u32>) -> Vec<u32> {
    const DEEPEST: usize = 64;
    std::iter::successors(Some(std::process::id()), |id| {
        parents(*id).filter(|id| *id > 1)
    })
    .take(DEEPEST)
    .collect()
}

fn from_proc() -> Result<Vec<Process>, String> {
    use std::fs;
    let entries = fs::read_dir("/proc").map_err(|error| format!("/proc: {error}"))?;
    let parent = |id: u32| {
        let status = fs::read(format!("/proc/{id}/status")).ok()?;
        let line = crate::git::lines(&status).find_map(|line| line.strip_prefix(b"PPid:"))?;
        std::str::from_utf8(line).ok()?.trim().parse().ok()
    };
    let own = own(parent);
    let mut running = Vec::new();
    for entry in entries.flatten() {
        let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        let folder = entry.path();
        let mut process = Process {
            id,
            parent: parent(id).unwrap_or_default(),
            name: git_line(fs::read(folder.join("comm")).unwrap_or_default()),
            ..Process::default()
        };
        process.open.extend(fs::read_link(folder.join("cwd")));
        for link in fs::read_dir(folder.join("fd"))
            .into_iter()
            .flatten()
            .flatten()
        {
            process.open.extend(fs::read_link(link.path()));
        }
        let maps = fs::read(folder.join("maps")).unwrap_or_default();
        process.open.extend(mapped(&maps));
        if !own.contains(&id) {
            process.arguments = fs::read(folder.join("cmdline")).unwrap_or_default();
        }
        running.push(process);
    }
    if running.is_empty() {
        return Err("/proc shows no programs".to_owned());
    }
    Ok(running)
}

/// The files that a program has mapped, such as itself and its libraries.
fn mapped(maps: &[u8]) -> impl Iterator<Item = PathBuf> {
    crate::git::lines(maps).filter_map(|line| {
        let start = line.iter().position(|byte| *byte == b'/')?;
        Some(PathBuf::from(OsStr::from_bytes(&line[start..])))
    })
}

fn git_line(mut line: Vec<u8>) -> OsString {
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    OsString::from_vec(line)
}

fn ask(program: &str, arguments: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new(program)
        .args(arguments)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| format!("{program}: {error}"))?;
    if output.stdout.is_empty() {
        return Err(format!("{program} gave no answer"));
    }
    Ok(output.stdout)
}

fn from_lsof() -> Result<Vec<Process>, String> {
    let program = if cfg!(target_os = "macos") {
        "/usr/sbin/lsof"
    } else {
        "lsof"
    };
    let open = ask(program, &["-n", "-P", "-l", "-w", "-F", "pRcn0"])?;
    let words = ask("ps", &["-axww", "-o", "pid=,ppid=,command="])?;
    let started: Vec<(u32, u32, &[u8])> = crate::git::lines(&words).filter_map(command).collect();
    let own = own(|id| {
        started
            .iter()
            .find(|(of, _, _)| *of == id)
            .map(|(_, parent, _)| *parent)
    });
    let mut running = opened(&open);
    for (id, parent, arguments) in started {
        if own.contains(&id) {
            continue;
        }
        match running.iter_mut().find(|process| process.id == id) {
            Some(process) => process.arguments = arguments.to_vec(),
            None => running.push(Process {
                id,
                parent,
                name: OsStr::from_bytes(
                    arguments
                        .split(|byte| *byte == b' ')
                        .next()
                        .unwrap_or_default(),
                )
                .to_owned(),
                open: Vec::new(),
                arguments: arguments.to_vec(),
            }),
        }
    }
    Ok(running)
}

/// Reads a line of ps: the program, the one that started it, and its words.
fn command(line: &[u8]) -> Option<(u32, u32, &[u8])> {
    let number = |line: &mut &[u8]| {
        *line = line.trim_ascii_start();
        let end = line.iter().position(|byte| *byte == b' ')?;
        let (number, rest) = line.split_at(end);
        *line = rest;
        std::str::from_utf8(number).ok()?.parse().ok()
    };
    let mut rest = line;
    let id = number(&mut rest)?;
    let parent = number(&mut rest)?;
    Some((id, parent, rest.trim_ascii_start()))
}

/// Reads the fields of lsof: a letter and a value, ended by a zero byte.
fn opened(answer: &[u8]) -> Vec<Process> {
    let mut running: Vec<Process> = Vec::new();
    for field in answer.split(|byte| *byte == 0) {
        let field = field.strip_prefix(b"\n").unwrap_or(field);
        let Some((letter, value)) = field.split_first() else {
            continue;
        };
        match (letter, running.last_mut()) {
            (b'p', _) => running.push(Process {
                id: String::from_utf8_lossy(value).parse().unwrap_or_default(),
                ..Process::default()
            }),
            (b'R', Some(process)) => {
                process.parent = String::from_utf8_lossy(value).parse().unwrap_or_default();
            }
            (b'c', Some(process)) => process.name = OsString::from_vec(unescape(value)),
            // The system itself and its devices are most of the answer.
            (b'n', Some(_))
                if [&b"/System/"[..], b"/dev/"]
                    .iter()
                    .any(|start| value.starts_with(start)) => {}
            (b'n', Some(process)) if value.starts_with(b"/") => {
                process
                    .open
                    .push(PathBuf::from(OsString::from_vec(unescape(value))));
            }
            _ => {}
        }
    }
    running
}

/// Undoes the way in which lsof writes what is not plain text.
fn unescape(value: &[u8]) -> Vec<u8> {
    let mut plain = Vec::with_capacity(value.len());
    let mut rest = value;
    while let Some((first, after)) = rest.split_first() {
        rest = after;
        let (byte, used) = match (first, after) {
            (b'\\', [b'x', high, low, ..]) => {
                let digits = [*high, *low];
                let digits = std::str::from_utf8(&digits).unwrap_or_default();
                match u8::from_str_radix(digits, 16) {
                    Ok(byte) => (byte, 3),
                    Err(_) => (b'\\', 0),
                }
            }
            (b'\\', [b'n', ..]) => (b'\n', 1),
            (b'\\', [b't', ..]) => (b'\t', 1),
            (b'\\', [b'r', ..]) => (b'\r', 1),
            (b'\\', [b'b', ..]) => (8, 1),
            (b'\\', [b'f', ..]) => (12, 1),
            (b'\\', [b'\\', ..]) => (b'\\', 1),
            (byte, _) => (*byte, 0),
        };
        plain.push(byte);
        rest = &rest[used..];
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_in_the_words_of_a_command() {
        assert!(names(b"vim\0/a/b/c.txt\0", b"/a/b"));
        assert!(names(b"code /a/b", b"/a/b"));
        assert!(names(b"code --folder=/a/b", b"/a/b"));
        assert!(!names(b"code /a/bc", b"/a/b"));
        assert!(!names(b"", b"/a/b"));
    }

    #[test]
    fn reads_the_fields_of_lsof() {
        let answer =
            b"p12\0R7\0czsh\0\nfcwd\0n/a/na\\xc3\\xafve\0\nf3\0npipe\0\np13\0cx\0\nfcwd\0n/\0\n";
        let running = opened(answer);
        assert_eq!((running.len(), running[0].parent), (2, 7));
        assert_eq!(running[0].open, [Path::new("/a/na\u{ef}ve")]);
        let processes = Processes {
            running,
            ..Processes::default()
        };
        assert_eq!(
            processes.using(Path::new("/a")),
            Some("zsh (12)".to_owned())
        );
        assert_eq!(processes.using(Path::new("/b")), None);
    }

    #[test]
    fn undoes_the_escapes_of_lsof() {
        assert_eq!(unescape(br"a\\x41\n\x41\xzz"), b"a\\x41\nA\\xzz");
    }

    #[test]
    fn reads_a_line_of_ps() {
        assert_eq!(
            command(b"  12     1 /bin/zsh -l"),
            Some((12, 1, &b"/bin/zsh -l"[..]))
        );
        assert_eq!(command(b"x"), None);
    }

    #[test]
    fn reads_what_is_mapped() {
        let maps = b"7f-80 r-xp 0000 08:01 12   /a/b c.so\n7f-80 rw-p 0000 00:00 0\n";
        assert_eq!(mapped(maps).collect::<Vec<_>>(), [Path::new("/a/b c.so")]);
    }

    #[test]
    fn sees_a_program_that_works_in_a_directory() {
        let folder = tempfile::tempdir().unwrap();
        let directory = folder.path().canonicalize().unwrap();
        // The shell ends at once, which leaves a program that is not a child.
        let output = Command::new("sh")
            .args(["-c", "sleep 60 > /dev/null 2>&1 & echo $!"])
            .current_dir(&directory)
            .output()
            .unwrap();
        let seen = Processes::look();
        let id = String::from_utf8(output.stdout).unwrap();
        assert!(
            Command::new("kill")
                .args(["-9", id.trim()])
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(seen.unknown, None);
        assert!(
            seen.using(&directory)
                .is_some_and(|name| name.contains("sleep"))
        );
        assert_eq!(seen.using(&directory.join("deeper")), None);
    }
}
