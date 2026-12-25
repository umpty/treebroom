//! Measures the budgets in docs/brief.md on repositories made for it.
#![expect(clippy::print_stdout, reason = "the numbers are the output")]

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PROGRAM: &str = env!("CARGO_BIN_EXE_treebroom");
const REPOSITORIES: usize = 10;
const WORKTREES: usize = 20;
const FILES: usize = 1000;
const STARTS: usize = 200;
const LISTS: usize = 10;

fn main() {
    let folder = tempfile::tempdir().expect("a temporary directory");
    let settings = folder.path().join("gitconfig");
    fs::write(
        &settings,
        "[user]\n\tname = t\n\temail = t@example.invalid\n[init]\n\tdefaultBranch = main\n",
    )
    .expect("it can be written");
    let mut starts = measure(STARTS, || run(&settings, folder.path(), &["--version"]));
    starts.sort();
    println!(
        "start            99th percentile {:?}",
        starts[STARTS * 99 / 100]
    );

    for number in 0..REPOSITORIES {
        repository(&settings, &folder.path().join(format!("repo{number}")));
    }
    let total = REPOSITORIES * WORKTREES;
    println!("{total} worktrees of {FILES} files in {REPOSITORIES} repositories");
    settle(&settings, folder.path());
    run(&settings, folder.path(), &["list"]);
    for arguments in [&["list"][..], &["list", "--no-size"]] {
        let mut times = measure(LISTS, || run(&settings, folder.path(), arguments));
        times.sort();
        println!(
            "{:<16} median {:?}, slowest {:?}",
            arguments.join(" "),
            times[LISTS / 2],
            times[LISTS - 1]
        );
    }
    memory(&settings, folder.path());
}

fn measure(times: usize, work: impl Fn()) -> Vec<Duration> {
    let once = |_| {
        let start = Instant::now();
        work();
        start.elapsed()
    };
    (0..times).map(once).collect()
}

fn run(settings: &Path, directory: &Path, arguments: &[&str]) {
    let status = Command::new(PROGRAM)
        .args(arguments)
        .current_dir(directory)
        .env("GIT_CONFIG_GLOBAL", settings)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("it runs");
    assert!(status.success(), "{arguments:?}");
}

/// Asks the time program of the system for the largest resident size.
fn memory(settings: &Path, directory: &Path) {
    let (option, unit) = if cfg!(target_os = "macos") {
        ("-l", 1)
    } else {
        ("-v", 1024)
    };
    let output = Command::new("/usr/bin/time")
        .args([option, PROGRAM, "list", "--quiet"])
        .current_dir(directory)
        .env("GIT_CONFIG_GLOBAL", settings)
        .stdout(Stdio::null())
        .output()
        .expect("/usr/bin/time runs");
    let text = String::from_utf8_lossy(&output.stderr);
    let line = text
        .lines()
        .find(|line| line.to_lowercase().contains("maximum resident"));
    let digits: String = line
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    let bytes = digits.parse::<u64>().unwrap_or_default() * unit;
    println!("resident memory  {} MiB", bytes / 1024 / 1024);
}

/// Lets git look at every worktree once, a little later. Until then it cannot
/// trust the times of files that are as new as its index, and reads them all.
fn settle(settings: &Path, directory: &Path) {
    std::thread::sleep(Duration::from_secs(2));
    for entry in fs::read_dir(directory).expect("it can be read") {
        let path = entry.expect("it can be read").path();
        if path.is_dir() {
            let mut git = Command::new("git");
            git.arg("status").current_dir(path).stdout(Stdio::null());
            let status = git.env("GIT_CONFIG_GLOBAL", settings).status();
            assert!(status.expect("git runs").success());
        }
    }
}

/// A repository whose worktrees are merged by squash, half of them, or open.
fn repository(settings: &Path, path: &Path) {
    let git = |directory: &Path, arguments: &[&str]| {
        let status = Command::new("git")
            .args(arguments)
            .current_dir(directory)
            .env("GIT_CONFIG_GLOBAL", settings)
            .stdout(Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "{arguments:?}");
    };
    fs::create_dir(path).expect("it is new");
    git(path, &["init", "--quiet"]);
    for number in 0..FILES {
        let folder = path.join(format!("src/{}", number / 50));
        fs::create_dir_all(&folder).expect("it can be made");
        fs::write(
            folder.join(format!("{number}.txt")),
            format!("{number}\n").repeat(20),
        )
        .expect("it can be written");
    }
    git(path, &["add", "--all"]);
    git(path, &["commit", "--quiet", "--message", "start"]);
    for number in 0..WORKTREES {
        let name = format!("work{number}");
        let place = format!("{}-{name}", path.display());
        git(path, &["worktree", "add", "--quiet", "-b", &name, &place]);
        let place = Path::new(&place);
        fs::write(place.join(format!("{name}.txt")), "x\n").expect("it can be written");
        git(place, &["add", "--all"]);
        git(place, &["commit", "--quiet", "--message", "work"]);
        if number % 2 == 0 {
            git(path, &["merge", "--quiet", "--squash", &name]);
            git(path, &["commit", "--quiet", "--message", "squashed"]);
        }
    }
}
