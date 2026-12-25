//! Finding repositories, and working in unusual ones.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;

use crate::lab::{Answer, Lab};

fn repositories(answer: &Answer) -> Vec<String> {
    let mut all: Vec<String> = answer
        .lines()
        .iter()
        .map(|line| {
            line["repository"]
                .as_str()
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap()
                .to_owned()
        })
        .collect();
    all.dedup();
    all
}

#[test]
fn many_repositories_below_a_directory() {
    let lab = Lab::new();
    for name in [
        "a/one",
        "a/deep/er/two",
        ".hidden/three",
        "node_modules/four",
    ] {
        fs::create_dir_all(lab.path(name)).unwrap();
        lab.git_in(name, &["init", "--quiet"]);
        lab.git_in(
            name,
            &["commit", "--quiet", "--allow-empty", "--message", "x"],
        );
        lab.git_in(name, &["branch", "side"]);
    }
    let answer = lab.run_in(".", &["list", "--json"]);
    assert_eq!(repositories(&answer), ["three", "two", "one"], "{answer:?}");
}

#[test]
fn a_directory_inside_a_repository_stands_for_it() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.write("repo/deep/er/x.txt", "x\n");
    let from_main = lab.run_in("repo/deep/er", &["list", "--json"]);
    let from_work = lab.run_in("work", &["list", "--json", "--quiet"]);
    assert_eq!(from_main.lines().len(), 1);
    assert_eq!(from_work.lines()[0]["path"], from_main.lines()[0]["path"]);
}

#[test]
fn a_path_without_any_repository() {
    let lab = Lab::empty();
    let answer = lab.run_in(".", &["list"]);
    assert_eq!(answer.code, Some(1));
    assert!(
        answer
            .err
            .contains("is not inside a git repository and contains none"),
        "{answer:?}"
    );
    let answer = lab.run_in(".", &["list", "nope"]);
    assert_eq!(answer.code, Some(1));
    assert!(
        answer.err.contains("nope: No such file or directory"),
        "{answer:?}"
    );
}

#[test]
fn a_bare_repository_with_worktrees() {
    let lab = Lab::new();
    lab.git(
        &lab.root,
        &["clone", "--quiet", "--bare", "server.git", "bare.git"],
    );
    lab.git_in(
        "bare.git",
        &[
            "worktree", "add", "--quiet", "-b", "work", "../work", "main",
        ],
    );
    lab.write("work/.env", "A=1\n");
    lab.write("work/x.txt", "x\n");
    lab.commit("work", "x");
    lab.git_in("bare.git", &["fetch", "--quiet", ".", "work:main"]);
    lab.verdict_with("work", &["../bare.git"])
        .stays_because("only here: .env");
    fs::remove_file(lab.path("work/.env")).unwrap();
    assert_eq!(lab.run(&["clean", "--yes", "../bare.git"]).code, Some(0));
    assert!(!lab.path("work").exists());
    assert_eq!(lab.run(&["undo", "../bare.git"]).code, Some(0));
    assert_eq!(lab.git_in("work", &["status", "--porcelain"]), "");
}

#[test]
fn a_mirror_is_left_alone() {
    let lab = Lab::new();
    lab.git(
        &lab.root,
        &["clone", "--quiet", "--mirror", "server.git", "mirror.git"],
    );
    let answer = lab.run_in("mirror.git", &["clean", "--yes"]);
    assert_eq!(answer.code, Some(1));
    assert!(
        answer.err.contains("it mirrors another repository"),
        "{answer:?}"
    );
}

#[test]
fn a_repository_kept_apart_from_its_files() {
    let lab = Lab::new();
    lab.git(
        &lab.root,
        &[
            "clone",
            "--quiet",
            "--separate-git-dir",
            "apart",
            "server.git",
            "files",
        ],
    );
    lab.git_in(
        "files",
        &[
            "worktree", "add", "--quiet", "-b", "work", "../work", "main",
        ],
    );
    lab.write("work/x.txt", "x\n");
    lab.commit("work", "x");
    lab.git_in("files", &["merge", "--quiet", "work"]);
    let answer = lab.run_in("files", &["clean", "--yes"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(!lab.path("work").exists());
}

#[test]
fn references_in_tables() {
    let lab = Lab::new();
    let arguments = ["init", "--quiet", "--ref-format=reftable", "tables"];
    if !lab
        .command("git", &lab.root)
        .args(arguments)
        .output()
        .unwrap()
        .status
        .success()
    {
        // This git is older than the format.
        return;
    }
    let commit = |directory: &str, name: &str| {
        lab.write(&format!("{directory}/{name}"), name);
        lab.commit(directory, name);
    };
    commit("tables", "one.txt");
    lab.git_in(
        "tables",
        &["worktree", "add", "--quiet", "-b", "work", "../work"],
    );
    lab.git_in(
        "tables",
        &["worktree", "add", "--quiet", "-b", "left", "../left"],
    );
    commit("work", "two.txt");
    commit("left", "three.txt");
    lab.git_in("left", &["checkout", "--quiet", "--detach"]);
    commit("left", "four.txt");
    lab.git_in("left", &["checkout", "--quiet", "left"]);
    lab.git_in("tables", &["merge", "--quiet", "--no-edit", "work"]);
    lab.git_in("tables", &["merge", "--quiet", "--no-edit", "left"]);
    lab.verdict_with("left", &["../tables"])
        .stays_because("only this worktree leads to it");
    lab.verdict_with("work", &["../tables"]).is_done();
    let head = lab.git_in("work", &["rev-parse", "HEAD"]);
    let answer = lab.run_in("tables", &["clean", "--yes"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(!lab.path("work").exists() && lab.path("left").exists());
    let answer = lab.run_in("tables", &["undo"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(lab.git_in("work", &["rev-parse", "HEAD"]), head);
    assert_eq!(lab.git_in("work", &["status", "--porcelain"]), "");
}

#[test]
fn names_with_a_longer_hash() {
    let lab = Lab::empty();
    lab.git(
        &lab.root,
        &["init", "--quiet", "--object-format=sha256", "repo"],
    );
    lab.write("repo/app.txt", "x\n");
    lab.commit("repo", "x");
    lab.fresh_worktree("work");
    lab.write("work/y.txt", "y\n");
    lab.commit("work", "y");
    lab.git_in("repo", &["merge", "--quiet", "--squash", "work"]);
    lab.git_in("repo", &["commit", "--quiet", "--message", "y"]);
    lab.verdict("work").is_done();
    assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
    assert_eq!(lab.run(&["undo"]).code, Some(0));
    assert_eq!(lab.git_in("work", &["status", "--porcelain"]), "");
}

#[test]
fn names_that_try_to_deceive() {
    let lab = Lab::new();
    let names = [
        "two words",
        "it's",
        "line\nbreak",
        "\u{1b}[2Kred",
        "right\u{202e}left",
        "-rf",
        "$(touch x)",
    ];
    for (number, name) in names.iter().enumerate() {
        let branch = format!("b{number}");
        let path = format!("../{name}");
        lab.git_in(
            "repo",
            &["worktree", "add", "--quiet", "-b", &branch, &path, "main"],
        );
        lab.write(&format!("{name}/{branch}.txt"), "x\n");
        lab.commit(name, "x");
        lab.git_in(
            "repo",
            &["merge", "--quiet", "--no-edit", "--no-ff", &branch],
        );
        lab.verdict(name).is_done();
    }
    let list = lab.run_in(".", &["list"]);
    let plan = lab.run_in(".", &["clean", "--dry-run"]);
    let removed = lab.run_in(".", &["clean", "--yes"]);
    assert_eq!(removed.code, Some(0), "{removed:?}");
    for answer in [&list, &plan, &removed] {
        let text = format!("{}{}", answer.out, answer.err);
        assert!(!text.contains(['\u{1b}', '\u{202e}']), "{text:?}");
        assert!(
            text.contains(r"$'line\nbreak'") && text.contains("./-rf"),
            "{text}"
        );
    }
    assert!(names.iter().all(|name| !lab.path(name).exists()));
    assert_eq!(lab.run(&["undo"]).code, Some(0));
    assert!(
        names
            .iter()
            .all(|name| lab.path(name).join("app.txt").exists())
    );
    assert!(!lab.path("x").exists());
}

#[test]
#[cfg(target_os = "linux")]
fn names_that_are_no_text() {
    let lab = Lab::new();
    let name = OsStr::from_bytes(b"na\xefve");
    let path = lab.root.join(name);
    let mut git = lab.command("git", &lab.path("repo"));
    let status = git
        .args(["worktree", "add", "--quiet", "-b", "work"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    lab.git_in(
        "repo",
        &["commit", "--quiet", "--allow-empty", "--message", "x"],
    );
    let answer = lab.run(&["list", "--json"]);
    assert_eq!(
        answer.lines()[0]["path_hex"]
            .as_str()
            .map(|hex| hex.ends_with("6e61ef7665")),
        Some(true)
    );
    assert_eq!(lab.run(&["clean", "--yes", "--idle", "0"]).code, Some(0));
    assert!(!path.exists());
    assert_eq!(lab.run(&["undo"]).code, Some(0));
    assert!(path.join("app.txt").exists());
}

#[test]
#[cfg(not(target_os = "linux"))]
fn quotes_bytes_that_are_no_text() {
    assert_eq!(OsStr::from_bytes(b"na\xefve").to_str(), None);
}

#[test]
fn variables_of_git_do_not_lead_elsewhere() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let mut program = lab.program("repo");
    program
        .args(["list", "--json"])
        .env("GIT_DIR", lab.path("server.git"))
        .env("GIT_WORK_TREE", lab.path("nowhere"))
        .env("GIT_INDEX_FILE", lab.path("no-index"))
        .env("GIT_TRACE", "1");
    let answer = Answer::new(&program.output().unwrap());
    assert_eq!(answer.lines()[0]["status"], "done", "{answer:?}");
}

#[test]
fn programs_in_the_settings_do_not_run() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let mark = lab.path("mark");
    let program = lab.path("spy.sh");
    lab.write("spy.sh", format!("#!/bin/sh\ntouch '{}'\n", mark.display()));
    fs::set_permissions(
        &program,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let program = program.to_string_lossy();
    lab.git_in("repo", &["config", "core.fsmonitor", &program]);
    lab.git_in("repo", &["config", "merge.spy.driver", &program]);
    fs::create_dir_all(lab.path("hooks")).unwrap();
    for hook in ["reference-transaction", "post-checkout"] {
        fs::copy(lab.path("spy.sh"), lab.path("hooks").join(hook)).unwrap();
    }
    lab.git_in(
        "repo",
        &[
            "config",
            "core.hooksPath",
            &lab.path("hooks").to_string_lossy(),
        ],
    );
    assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
    assert_eq!(lab.run(&["undo"]).code, Some(0));
    assert!(!mark.exists());
}
