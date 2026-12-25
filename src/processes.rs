//! Seeing which directories running programs are using.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, BufReader};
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
    /// The directories in question in which it works or has a file open.
    open: HashSet<PathBuf>,
    /// The words it was started with.
    arguments: Vec<u8>,
}

impl Processes {
    /// Looks which programs use these directories. A virtual machine can have
    /// hundreds of thousands of files open, so only the directories are kept.
    pub(crate) fn look(directories: &HashSet<&Path>) -> Self {
        let find = |path: &Path| -> Vec<PathBuf> {
            let known = path.ancestors().filter(|above| directories.contains(above));
            known.map(Path::to_owned).collect()
        };
        let looked = if cfg!(target_os = "linux") {
            from_proc(&find)
        } else {
            from_lsof(&find)
        };
        let (running, unknown) = match looked {
            Ok(running) => (others(running), None),
            Err(message) => (Vec::new(), Some(message)),
        };
        Self {
            running,
            here: std::env::current_dir().ok(),
            unknown,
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
            process.open.contains(directory)
                || names(&process.arguments, directory.as_os_str().as_bytes())
        })?;
        Some(format!("{} ({})", quote(&user.name), user.id))
    }
}

/// Leaves out this program with the ones it started, and the services of macOS.
fn others(mut running: Vec<Process>) -> Vec<Process> {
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
    running.retain(|process| !own.contains(&process.id) && !is_service(&process.name));
    running
}

/// Whether a program of macOS has files open without anybody using them. The
/// indexers read every new file for a moment. A virtual machine, such as that
/// of Docker, keeps whatever a container once saw in a shared folder.
fn is_service(name: &OsStr) -> bool {
    const INDEXERS: [&str; 6] = [
        "mds",
        "mds_stores",
        "mdworker",
        "mdworker_shared",
        "fseventsd",
        "backupd",
    ];
    cfg!(target_os = "macos")
        && (INDEXERS.iter().any(|known| name == *known)
            || name.as_bytes().starts_with(b"com.apple.Virtualization"))
}

/// Whether the words of a command contain a path or something below it.
fn names(arguments: &[u8], path: &[u8]) -> bool {
    let ends = |byte: Option<&u8>| byte.is_none_or(|byte| b"/\0 \t\n'\":,;".contains(byte));
    // Every path that is looked for begins with a slash, and few bytes are one.
    let starts = arguments
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'/');
    starts.map(|(start, _)| &arguments[start..]).any(|rest| {
        rest.strip_prefix(path)
            .is_some_and(|rest| ends(rest.first()))
    })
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

fn from_proc(find: &impl Fn(&Path) -> Vec<PathBuf>) -> Result<Vec<Process>, String> {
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
        let mut paths: Vec<PathBuf> = fs::read_link(folder.join("cwd")).into_iter().collect();
        for link in fs::read_dir(folder.join("fd"))
            .into_iter()
            .flatten()
            .flatten()
        {
            paths.extend(fs::read_link(link.path()));
        }
        paths.extend(mapped(&fs::read(folder.join("maps")).unwrap_or_default()));
        process
            .open
            .extend(paths.iter().flat_map(|path| find(path)));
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

fn from_lsof(find: &impl Fn(&Path) -> Vec<PathBuf>) -> Result<Vec<Process>, String> {
    let program = if cfg!(target_os = "macos") {
        "/usr/sbin/lsof"
    } else {
        "lsof"
    };
    let mut lsof = Command::new(program)
        .args(["-n", "-P", "-l", "-w", "-F", "pRcn0"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("{program}: {error}"))?;
    // The answer is several megabytes long, so it is read as it comes.
    let answer = lsof.stdout.take().map_or(Ok(Vec::new()), |answer| {
        opened(BufReader::new(answer), find)
    });
    let ended = lsof.wait();
    let mut running = answer
        .and_then(|running| ended.map(|_| running))
        .map_err(|error| format!("{program}: {error}"))?;
    if running.is_empty() {
        return Err(format!("{program} gave no answer"));
    }
    let words = ask("ps", &["-axww", "-o", "pid=,ppid=,command="])?;
    let started: Vec<(u32, u32, &[u8])> = crate::git::lines(&words).filter_map(command).collect();
    let own = own(|id| {
        started
            .iter()
            .find(|(of, _, _)| *of == id)
            .map(|(_, parent, _)| *parent)
    });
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
                open: HashSet::new(),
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
fn opened(answer: impl BufRead, find: impl Fn(&Path) -> Vec<PathBuf>) -> io::Result<Vec<Process>> {
    let mut running: Vec<Process> = Vec::new();
    for field in answer.split(0) {
        let field = field?;
        let field = field.strip_prefix(b"\n").unwrap_or(&field);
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
            (b'n', Some(process)) if value.starts_with(b"/") => {
                let path = PathBuf::from(OsString::from_vec(unescape(value)));
                process.open.extend(find(&path));
            }
            _ => {}
        }
    }
    Ok(running)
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
        let running = opened(&answer[..], |path| {
            if path.starts_with("/a/na\u{ef}ve") {
                vec![PathBuf::from("/a"), path.to_owned()]
            } else {
                Vec::new()
            }
        })
        .unwrap();
        assert_eq!((running.len(), running[0].parent), (2, 7));
        assert_eq!(running[0].open.len(), 2);
        assert_eq!(running[1].open.len(), 0);
        let processes = Processes {
            running,
            ..Processes::default()
        };
        assert_eq!(
            processes.using(Path::new("/a")),
            Some("zsh (12)".to_owned())
        );
        assert!(processes.using(Path::new("/a/na\u{ef}ve")).is_some());
        for other in ["/b", "/a/n", "/a/na\u{ef}ve/x"] {
            assert_eq!(processes.using(Path::new(other)), None);
        }
    }

    #[test]
    fn leaves_out_itself_and_what_it_started() {
        let process = |id, parent, name: &str| Process {
            id,
            parent,
            name: name.into(),
            ..Process::default()
        };
        let own = std::process::id();
        let left = others(vec![
            process(1, 0, "launchd"),
            process(own, 1, "treebroom"),
            process(own + 2, own + 1, "git-lfs"),
            process(own + 1, own, "git"),
            process(own + 3, 1, "vim"),
            process(own + 4, 1, "com.apple.Virtualization.Virtua"),
        ]);
        let names: Vec<_> = left.iter().map(|process| &*process.name).collect();
        let expected = if cfg!(target_os = "macos") { 2 } else { 3 };
        assert_eq!(names[..2], ["launchd", "vim"]);
        assert_eq!(names.len(), expected);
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
        let seen = Processes::look(&HashSet::from([&*directory]));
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
