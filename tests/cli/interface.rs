//! Options, output and exit codes.

use std::fs;
use std::process::Stdio;

use crate::lab::{Answer, Lab, snapshot};

#[test]
fn help_describes_everything() {
    let lab = Lab::empty();
    for arguments in [
        &["--help"][..],
        &["-h"],
        &["list", "--help"],
        &["clean", "-h"],
        &["undo", "-h"],
        &["empty", "--help"],
    ] {
        let answer = lab.run_in(".", arguments);
        assert_eq!(
            (answer.code, answer.err.as_str()),
            (Some(0), ""),
            "{arguments:?}"
        );
        assert!(answer.out.contains("Usage: treebroom") && answer.out.contains("Example"));
    }
    let answer = lab.run_in(".", &["--version"]);
    assert_eq!(
        answer.out,
        format!("treebroom {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn wrong_usage_is_explained() {
    let lab = Lab::empty();
    for (arguments, message) in [
        (&["lst"][..], "similar"),
        (&["list", "--jsn"], "--json"),
        (&["list", "--idle", "x"], "invalid"),
        (&["undo", "--list", "--run", "x"], "cannot be used"),
        (&[], "Usage: "),
    ] {
        let answer = lab.run_in(".", arguments);
        assert_eq!(
            (answer.code, answer.out.as_str()),
            (Some(2), ""),
            "{arguments:?}"
        );
        assert!(
            answer.err.contains(message) && answer.err.contains("Usage: "),
            "{answer:?}"
        );
    }
}

#[test]
fn prints_scripts_and_manuals() {
    let lab = Lab::empty();
    for shell in ["bash", "zsh", "fish"] {
        assert!(
            lab.run_in(".", &["completions", shell])
                .out
                .contains("treebroom")
        );
    }
    assert!(lab.run_in(".", &["man"]).out.contains(".TH treebroom"));
    for page in ["list", "clean", "undo", "empty"] {
        let answer = lab.run_in(".", &["man", page]);
        assert!(
            answer.out.contains(&format!("treebroom\\-{page}")),
            "{page}: {}",
            answer.out
        );
    }
}

#[test]
fn nothing_is_removed_without_consent() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    for command in ["clean", "empty"] {
        let answer = lab.run(&[command]);
        assert_eq!(answer.code, Some(2));
        assert!(answer.err.contains("nobody to ask"), "{answer:?}");
    }
    let before = snapshot(&lab.root);
    let answer = lab.run(&["clean", "--dry-run"]);
    assert_eq!(answer.code, Some(0));
    assert!(
        answer
            .err
            .contains("would remove 1 worktree and 1 branch of "),
        "{answer:?}"
    );
    lab.run(&["list"]);
    lab.run(&["undo", "--list"]);
    lab.run(&["empty", "--dry-run"]);
    assert_eq!(snapshot(&lab.root), before);
}

#[test]
fn a_plan_names_what_the_run_removes() {
    let lab = Lab::new();
    for name in ["one", "two", "three"] {
        lab.squashed_worktree(name);
    }
    lab.git_in("repo", &["worktree", "remove", "three"]);
    lab.write("two/mine.txt", "mine\n");
    let names = |answer: &Answer, action: &str| {
        let lines = answer.lines();
        assert!(
            lines.iter().all(|line| line["action"] == action),
            "{answer:?}"
        );
        let name = |line: &serde_json::Value| line["branch"].as_str().unwrap().to_owned();
        lines.iter().map(name).collect::<Vec<_>>()
    };
    let plan = names(&lab.run(&["clean", "--dry-run", "--json"]), "would_remove");
    let done = names(&lab.run(&["clean", "--yes", "--json"]), "removed");
    assert_eq!(plan, ["one", "three"]);
    assert_eq!(done, plan);
}

#[test]
fn a_summary_tells_what_ignored_files_hold_back() {
    let lab = Lab::new();
    for name in ["one", "two", "three"] {
        lab.squashed_worktree(name);
        lab.write(&format!("{name}/dist/app.js"), "x\n");
    }
    lab.write("three/mine.txt", "mine\n");
    let hint = "0 worktrees and 0 branches may go. Only ignored files keep 2 more worktrees, --disposable names those that may go";
    let answer = lab.run(&["list"]);
    assert!(answer.err.contains(hint), "{answer:?}");
    let answer = lab.run(&["list", "--disposable", "dist"]);
    assert!(
        answer.err.contains("2 worktrees and 2 branches of"),
        "{answer:?}"
    );
}

#[test]
fn quiet_leaves_only_errors() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    for arguments in [
        &["list", "--quiet"][..],
        &["clean", "--yes", "-q"],
        &["undo", "--quiet"],
        &["undo", "--list", "-q"],
    ] {
        let answer = lab.run(arguments);
        assert_eq!(
            (answer.code, answer.err.as_str()),
            (Some(0), ""),
            "{arguments:?}"
        );
    }
    fs::write(lab.path("repo/.git/info/grafts"), "x\n").unwrap();
    assert_ne!(lab.run(&["list", "--quiet"]).err, "");
}

#[test]
fn colour_only_when_it_is_wanted() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    assert!(!lab.run(&["list"]).out.contains('\u{1b}'));
    assert!(
        lab.run(&["list", "--color", "always"])
            .out
            .contains("\u{1b}[32mdone")
    );
}

#[test]
fn a_closed_pipe_ends_quietly() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let mut child = lab
        .program("repo")
        .args(["list", "--quiet"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let answer = Answer::new(&child.wait_with_output().unwrap());
    assert_eq!((answer.code, answer.err.as_str()), (Some(0), ""));
}

#[test]
fn sizes_are_measured_unless_told_otherwise() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.write("work/node_modules/a/a.js", vec![b'x'; 200_000]);
    let line = &lab.verdict("work").0;
    assert!(line["bytes"].as_u64().unwrap() > 200_000);
    assert!(line["build_directories"][0]["bytes"].as_u64().unwrap() >= 200_000);
    let line = &lab.verdict_with("work", &["--no-size"]).0;
    assert!(line["bytes"].is_null() && line["status"] == "done");
}

#[test]
fn a_git_that_is_missing_or_too_old() {
    let lab = Lab::new();
    let empty = lab.path("empty");
    fs::create_dir(&empty).unwrap();
    let run = || {
        Answer::new(
            &lab.program("repo")
                .arg("list")
                .env("PATH", &empty)
                .output()
                .unwrap(),
        )
    };
    let answer = run();
    assert_eq!(answer.code, Some(1));
    assert!(answer.err.contains("cannot run git"), "{answer:?}");
    lab.write("empty/git", "#!/bin/sh\necho git version 2.17.1\n");
    fs::set_permissions(
        lab.path("empty/git"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let answer = run();
    assert!(answer.err.contains("git 2.17.1 is too old"), "{answer:?}");
}

#[test]
fn output_that_nobody_reads_does_not_hide_a_run() {
    let lab = Lab::new();
    lab.squashed_worktree("one");
    lab.squashed_worktree("two");
    let mut child = lab
        .program("repo")
        .args(["clean", "--yes"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let answer = Answer::new(&child.wait_with_output().unwrap());
    assert_eq!(answer.code, Some(1));
    assert!(
        answer.err.contains("stopped, because the output"),
        "{answer:?}"
    );
    assert!(
        answer.err.contains("undo with: treebroom undo"),
        "{answer:?}"
    );
    assert!(!lab.path("one").exists() && lab.path("two").exists());
}

#[test]
fn a_signal_ends_the_question() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let program = env!("CARGO_BIN_EXE_treebroom");
    let mut script = lab.command("script", &lab.path("repo"));
    if cfg!(target_os = "macos") {
        script.args(["-q", "/dev/null", program, "clean"]);
    } else {
        script.args(["-qec", &format!("exec {program} clean"), "/dev/null"]);
    }
    let mut child = script
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut screen = child.stdout.take().unwrap();
    let mut text = String::new();
    let mut byte = [0];
    while !text.contains("[y/N]") {
        std::io::Read::read_exact(&mut screen, &mut byte).unwrap();
        text.push(char::from(byte[0]));
    }
    let mut stdin = child.stdin.take().unwrap();
    std::io::Write::write_all(&mut stdin, b"\x03").unwrap();
    let status = child.wait().unwrap();
    drop(stdin);
    assert_eq!(status.code(), Some(130), "{text}");
    assert!(lab.path("work").exists());
}

/// Runs in a terminal of its own, made by the script program of the system.
fn in_a_terminal(lab: &Lab, keys: &str) -> String {
    let program = env!("CARGO_BIN_EXE_treebroom");
    let mut script = lab.command("script", &lab.path("repo"));
    if cfg!(target_os = "macos") {
        script.args(["-q", "/dev/null", program, "clean"]);
    } else {
        script.args(["-qec", &format!("{program} clean"), "/dev/null"]);
    }
    let mut child = script
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    std::io::Write::write_all(&mut stdin, keys.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    drop(stdin);
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn asks_in_a_terminal() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    for keys in ["n\n", "\n", "yikes\n"] {
        let text = in_a_terminal(&lab, keys);
        assert!(text.contains("Remove 1 worktree and 1 branch of"), "{text}");
        assert!(text.contains("nothing was changed"), "{text}");
        assert!(lab.path("work").exists());
    }
    let text = in_a_terminal(&lab, "y\n");
    assert!(text.contains("undo with: treebroom undo --run"), "{text}");
    assert!(!lab.path("work").exists());
}
