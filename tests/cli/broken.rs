//! Worktrees that are not where git expects them.

use std::fs;

use crate::lab::Lab;

#[test]
fn a_directory_that_was_deleted_by_hand() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.worktree("open");
    for name in ["work", "open"] {
        fs::remove_dir_all(lab.path(name)).unwrap();
        let verdict = lab.verdict(name);
        assert_eq!(verdict.status(), "broken");
        assert!(
            verdict.reasons().contains("its directory is not there"),
            "{verdict:?}"
        );
    }
    // It can lie on a disk that is not mounted now.
    let answer = lab.run(&["clean", "--yes", "--forgotten", "--idle", "0"]);
    assert!(answer.err.contains("nothing may go"), "{answer:?}");
    assert!(
        lab.run(&["list"])
            .err
            .contains("2 worktrees without a directory")
    );
    assert!(lab.path("repo/.git/worktrees/work").exists() && lab.has_branch("work"));
    assert_eq!(lab.run(&["clean", "--yes", "--missing"]).code, Some(0));
    assert_eq!(lab.git_in("repo", &["worktree", "list"]).lines().count(), 1);
    assert!(!lab.has_branch("work") && lab.has_branch("open"));
    assert_eq!(lab.run(&["undo"]).code, Some(0));
    assert_eq!(lab.git_in("repo", &["worktree", "list"]).lines().count(), 3);
    assert!(lab.has_branch("work"));
}

#[test]
fn a_deleted_directory_whose_entry_holds_work() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.write("work/conf.txt", "staged\n");
    lab.git_in("work", &["add", "conf.txt"]);
    fs::remove_dir_all(lab.path("work")).unwrap();
    lab.verdict("work").stays_because("1 file staged: conf.txt");
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.git_in("work", &["checkout", "--quiet", "--detach"]);
    lab.write("work/more.txt", "more\n");
    lab.commit("work", "more");
    fs::remove_dir_all(lab.path("work")).unwrap();
    lab.verdict("work").stays_because("in no branch");
    lab.run(&["clean", "--yes", "--missing", "--forgotten", "--idle", "0"]);
    assert!(lab.path("repo/.git/worktrees/work").exists());
}

#[test]
fn a_disk_that_may_be_missing() {
    let lab = Lab::new();
    lab.git_in(
        "repo",
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "work",
            "../disk/work",
            "main",
        ],
    );
    fs::remove_dir_all(lab.path("disk")).unwrap();
    let verdict = lab.verdict("disk/work");
    verdict.stays_because("cannot be reached, a disk may be missing");
    lab.run(&["clean", "--yes", "--missing", "--forgotten", "--idle", "0"]);
    assert!(lab.path("repo/.git/worktrees/work").exists());
}

#[test]
fn a_directory_that_was_moved_by_hand() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    fs::rename(lab.path("work"), lab.path("it's moved")).unwrap();
    let verdicts = lab.verdicts(&[&lab.root.to_string_lossy()]);
    let verdict = verdicts
        .iter()
        .find(|verdict| verdict.0["branch"] == "work")
        .unwrap();
    verdict.stays_because("was moved to");
    let reasons = verdict.reasons();
    let command = reasons
        .split_once("repair: ")
        .unwrap()
        .1
        .split("; ")
        .next()
        .unwrap();
    let output = lab
        .command("sh", &lab.root)
        .args(["-c", command])
        .output()
        .unwrap();
    assert!(output.status.success(), "{command}: {output:?}");
    lab.verdict("it's moved").is_done();
}

#[test]
fn a_directory_that_was_copied() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let status = lab
        .command("cp", &lab.root)
        .args(["-R", "work", "copy"])
        .status()
        .unwrap();
    assert!(status.success());
    let answer = lab.run_in(".", &["list"]);
    assert!(answer.out.contains("copy  a copy of "), "{answer:?}");
    lab.run_in(".", &["clean", "--yes"]);
    assert!(lab.path("copy/work.txt").exists() && !lab.path("work").exists());
}

#[test]
fn a_repository_that_was_renamed() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    fs::rename(lab.path("repo"), lab.path("new name")).unwrap();
    let answer = lab.run_in("new name", &["list", "--json"]);
    let reason = answer.lines()[0]["reasons"][0].as_str().unwrap().to_owned();
    assert!(
        reason.starts_with("looks for its repository at "),
        "{answer:?}"
    );
    let command = reason.split_once("repair: ").unwrap().1;
    let output = lab
        .command("sh", &lab.root)
        .args(["-c", command])
        .output()
        .unwrap();
    assert!(output.status.success(), "{command}: {output:?}");
    let answer = lab.run_in("new name", &["list", "--json"]);
    assert_eq!(answer.lines()[0]["status"], "done", "{answer:?}");
}

#[test]
fn a_repository_that_is_gone() {
    let lab = Lab::new();
    lab.worktree("work");
    fs::rename(lab.path("repo"), lab.path("other")).unwrap();
    let answer = lab.run_in("work", &["list"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(
        answer.out.contains("the repository it belongs to is gone"),
        "{answer:?}"
    );
    let answer = lab.run_in("work", &["clean", "--yes"]);
    assert!(answer.err.contains("nothing may go"), "{answer:?}");
    assert!(lab.path("work/work.txt").exists());
}

#[test]
fn something_else_in_its_place() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    fs::remove_dir_all(lab.path("work")).unwrap();
    lab.write("work/mine.txt", "mine\n");
    lab.verdict("work")
        .stays_because("something else is where its files should be");
    lab.run(&["clean", "--yes", "--forgotten", "--idle", "0"]);
    assert_eq!(lab.read("work/mine.txt"), "mine\n");
    fs::remove_dir_all(lab.path("work")).unwrap();
    lab.write("work", "a file\n");
    lab.verdict("work").stays_because("something else");
    fs::remove_file(lab.path("work")).unwrap();
    lab.git(&lab.root, &["clone", "--quiet", "server.git", "work"]);
    lab.verdict("work").stays_because("something else");
    lab.run(&["clean", "--yes", "--forgotten", "--idle", "0"]);
    assert!(lab.path("work/app.txt").exists());
}

#[test]
fn a_file_of_git_that_makes_no_sense() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.write("repo/.git/worktrees/work/HEAD", "\u{1b}[31mnonsense\n");
    let answer = lab.run(&["list"]);
    assert_eq!(answer.code, Some(1));
    assert!(
        answer.err.contains("worktrees/work/HEAD cannot be read"),
        "{answer:?}"
    );
    lab.write("repo/.git/worktrees/work/HEAD", "ref: refs/heads/work\n");
    lab.write("repo/.git/worktrees/work/index", "nonsense");
    let verdict = lab.verdict("work");
    verdict.stays_because("cannot be examined");
}
