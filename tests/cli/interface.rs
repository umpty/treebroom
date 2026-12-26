//! Options, output and exit codes.

use std::fs;
use std::io::{Read, Write};
use std::process::{Child, ChildStdout, Stdio};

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
    let hint = "0 worktrees and 0 branches may go. Only ignored files keep 2 more worktrees, --generated or --disposable lets them go";
    let answer = lab.run(&["list"]);
    assert!(answer.err.contains(hint), "{answer:?}");
    for arguments in [
        &["list", "--disposable", "dist"][..],
        &["list", "--generated"],
    ] {
        let answer = lab.run(arguments);
        assert!(
            answer.err.contains("2 worktrees and 2 branches of"),
            "{answer:?}"
        );
    }
    for (value, is_yes) in [("", false), ("false", false), ("on", true)] {
        lab.git_in("repo", &["config", "treebroom.generated", value]);
        let answer = lab.run(&["list"]);
        let found = answer.err.contains("2 worktrees and 2 branches of");
        assert_eq!(found, is_yes, "{value:?}: {answer:?}");
    }
    lab.git_in("repo", &["config", "treebroom.generated", "true"]);
    assert!(
        lab.run(&["list"])
            .err
            .contains("2 worktrees and 2 branches of")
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

/// A question that is open in a terminal, made by the script program of the
/// system.
struct Question {
    child: Child,
    screen: ChildStdout,
    text: String,
}

impl Question {
    fn new(lab: &Lab) -> Self {
        let program = env!("CARGO_BIN_EXE_treebroom");
        let mut script = lab.command("script", &lab.path("repo"));
        if cfg!(target_os = "macos") {
            script.args(["-q", "/dev/null", program, "clean"]);
        } else {
            script.args(["-qec", &format!("exec {program} clean"), "/dev/null"]);
        }
        script.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = script.spawn().unwrap();
        let mut screen = child.stdout.take().unwrap();
        let mut text = String::new();
        let mut byte = [0];
        while !text.contains("[y/N]") {
            screen.read_exact(&mut byte).unwrap();
            text.push(char::from(byte[0]));
        }
        Self {
            child,
            screen,
            text,
        }
    }

    fn answer(mut self, keys: &str) -> (Option<i32>, String) {
        let mut stdin = self.child.stdin.take().unwrap();
        stdin.write_all(keys.as_bytes()).unwrap();
        let mut rest = Vec::new();
        self.screen.read_to_end(&mut rest).unwrap();
        let status = self.child.wait().unwrap();
        drop(stdin);
        self.text.push_str(&String::from_utf8_lossy(&rest));
        (status.code(), self.text)
    }
}

#[test]
fn asks_in_a_terminal() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    for (keys, code) in [("n\n", 1), ("\n", 1), ("yikes\n", 1), ("\u{3}", 130)] {
        let (found, text) = Question::new(&lab).answer(keys);
        assert_eq!(found, Some(code), "{keys:?}: {text}");
        assert!(text.contains("Remove 1 worktree and 1 branch of"), "{text}");
        assert_eq!(text.contains("nothing was changed"), code == 1, "{text}");
        assert!(lab.path("work").exists());
    }
    let (code, text) = Question::new(&lab).answer("y\n");
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("undo with: treebroom undo --run"), "{text}");
    assert!(!lab.path("work").exists());
}

#[test]
fn what_happens_while_the_question_is_open() {
    type Change = fn(&Lab);
    let changes: [(Change, &str); 6] = [
        (
            |lab| lab.write("work/mine.txt", "mine\n"),
            "1 file not in git: mine.txt",
        ),
        (
            |lab| _ = lab.git_in("repo", &["worktree", "lock", "../work"]),
            "locked by now",
        ),
        (
            |lab| {
                lab.write("work/mine.txt", "mine\n");
                lab.commit("work", "mine");
            },
            "its commit is another one",
        ),
        (
            |lab| _ = lab.git_in("work", &["checkout", "--quiet", "--detach", "HEAD~1"]),
            "its commit is another one",
        ),
        (
            |lab| {
                let arguments = ["worktree", "add", "--force", "../again", "work"];
                lab.git_in("repo", &arguments);
            },
            "its branch is checked out elsewhere by now",
        ),
        (
            |lab| lab.write("work/node_modules/a/a.js", "x\n"),
            "node_modules is new",
        ),
    ];
    for (change, reason) in changes {
        let lab = Lab::new();
        lab.squashed_worktree("work");
        let question = Question::new(&lab);
        change(&lab);
        let before = snapshot(&lab.path("work"));
        let refs = lab.git_in("repo", &["for-each-ref"]);
        let (code, text) = question.answer("y\n");
        assert_eq!(code, Some(1), "{text}");
        assert!(text.contains(reason), "{reason}: {text}");
        assert_eq!(snapshot(&lab.path("work")), before);
        assert_eq!(lab.git_in("repo", &["for-each-ref"]), refs);
    }
}

#[test]
fn a_base_that_is_reset_while_the_question_is_open() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let question = Question::new(&lab);
    lab.git_in("repo", &["reset", "--quiet", "--hard", "main~1"]);
    lab.git_in("repo", &["push", "--quiet", "--force", "origin", "main"]);
    let (code, text) = question.answer("y\n");
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains("a branch that it was merged into was reset"),
        "{text}"
    );
    assert!(lab.path("work").exists() && lab.has_branch("work"));
}

#[test]
fn a_base_that_goes_on_while_the_question_is_open() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let question = Question::new(&lab);
    lab.write("repo/later.txt", "later\n");
    lab.commit("repo", "later");
    assert_eq!(question.answer("y\n").0, Some(0));
    assert!(!lab.path("work").exists());
}

#[test]
fn a_branch_that_moves_while_the_question_is_open() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.git_in("repo", &["worktree", "remove", "work"]);
    let question = Question::new(&lab);
    lab.git_in("repo", &["branch", "--force", "work", "main~1"]);
    let commit = lab.git_in("repo", &["rev-parse", "work"]);
    let (code, text) = question.answer("y\n");
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("its commit is another one"), "{text}");
    assert_eq!(lab.git_in("repo", &["rev-parse", "work"]), commit);
}
