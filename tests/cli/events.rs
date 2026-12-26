//! What others do while the program is at work. A git that runs a script before
//! its commands makes it happen at the same moment every time.

use std::fs;
use std::process::Command;

use crate::lab::{Answer, Lab, snapshot};

const HOLDS: &str = "*' update-ref refs/treebroom/'*";

/// Starts a program that works in a directory. It must not hold the output of
/// the command that it interrupts.
fn start_in(directory: &str) -> String {
    format!(
        "here=$PWD; cd \"$root/{directory}\"; sleep 300 < /dev/null > /dev/null 2>&1 & \\
         echo $! > \"$root/id\"; cd \"$here\""
    )
}

#[test]
fn a_program_that_starts_during_the_run() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    // A second repository, which comes after the first one.
    lab.git(&lab.root, &["clone", "--quiet", "server.git", "second"]);
    lab.git_in(
        "second",
        &["worktree", "add", "--quiet", "-b", "other", "../other"],
    );
    lab.write("other/other.txt", "x\n");
    lab.commit("other", "other");
    lab.git_in(
        "second",
        &["merge", "--quiet", "--no-ff", "--no-edit", "other"],
    );
    let start = start_in("other");
    let script = format!("case \"$all\" in {HOLDS}) once mark && {{ {start}; }} ;; esac");
    let mut program = lab.spied(".", &script);
    program.args(["clean", "--yes", "--json", "repo", "second"]);
    let answer = Answer::new(&program.output().unwrap());
    let id = lab.read("id");
    Command::new("kill")
        .args(["-9", id.trim()])
        .status()
        .unwrap();
    assert!(!lab.path("work").exists(), "{answer:?}");
    assert!(lab.path("other/other.txt").exists(), "{answer:?}");
    assert!(answer.err.contains("in use by"), "{answer:?}");
}

#[test]
fn a_program_that_starts_while_one_repository_takes_long() {
    let lab = Lab::new();
    lab.squashed_worktree("one");
    lab.squashed_worktree("two");
    let start = start_in("two");
    let script = format!("case \"$all\" in {HOLDS}) once mark && {{ {start}; sleep 4; }} ;; esac");
    let output = lab.spied("repo", &script).args(["clean", "--yes"]).output();
    let answer = Answer::new(&output.unwrap());
    let id = lab.read("id");
    Command::new("kill")
        .args(["-9", id.trim()])
        .status()
        .unwrap();
    assert!(!lab.path("one").exists(), "{answer:?}");
    assert!(lab.path("two").exists(), "{answer:?}");
}

#[test]
fn a_file_that_appears_between_the_last_look_and_the_removal() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let script = format!("case \"$all\" in {HOLDS}) echo mine > \"$root/work/mine.txt\" ;; esac");
    let answer = Answer::new(
        &lab.spied("repo", &script)
            .args(["clean", "--yes"])
            .output()
            .unwrap(),
    );
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer
            .err
            .contains("changed meanwhile: 1 file not in git: mine.txt"),
        "{answer:?}"
    );
    assert_eq!(lab.read("work/mine.txt"), "mine\n");
    assert!(lab.has_branch("work"));
    lab.git_in("work", &["rev-parse", "HEAD"]);
}

#[test]
fn a_kill_right_after_the_commits_are_held() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let before = snapshot(&lab.path("work"));
    let script = format!("case \"$all\" in {HOLDS}) \"$real\" \"$@\"; kill -9 $PPID; exit ;; esac");
    lab.spied("repo", &script)
        .args(["clean", "--yes"])
        .output()
        .unwrap();
    assert_ne!(lab.git_in("repo", &["for-each-ref", "refs/treebroom"]), "");
    let answer = lab.run(&["undo"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(lab.git_in("repo", &["for-each-ref", "refs/treebroom"]), "");
    assert_eq!(snapshot(&lab.path("work")), before);
}

#[test]
fn objects_that_git_removes_at_the_same_moment() {
    let remove = "oid=${all##* refs/treebroom/}; oid=${oid#* }; oid=${oid% }; \
                  rest=${oid#??}; rm -f \"objects/${oid%\"$rest\"}/$rest\"";
    // Once is bad luck. Every time means that nothing can be kept.
    for (condition, is_removed) in [("once mark &&", true), ("", false)] {
        let lab = Lab::new();
        lab.squashed_worktree("work");
        let script = format!(
            "case \"$all\" in {HOLDS}) \"$real\" \"$@\"; {condition} {{ {remove}; }}; exit 0 ;; esac"
        );
        let mut program = lab.spied("repo", &script);
        let answer = Answer::new(&program.args(["clean", "--yes"]).output().unwrap());
        let found = (lab.path("work").exists(), answer.code);
        assert_eq!(
            found,
            (!is_removed, Some(i32::from(!is_removed))),
            "{answer:#?}"
        );
        // A reference to a missing object would stop it.
        lab.git_in("repo", &["gc", "--quiet", "--prune=now"]);
        let undo = lab.run(&["undo"]);
        if is_removed {
            assert_eq!(undo.code, Some(0), "{undo:#?} after {answer:#?}");
        } else {
            assert!(
                undo.err.contains("nothing is kept for undo here"),
                "{undo:#?} after {answer:#?}"
            );
            assert_eq!(lab.git_in("repo", &["for-each-ref", "refs/treebroom"]), "");
        }
        lab.git_in("work", &["log", "-1"]);
    }
}

#[test]
fn a_reference_that_cannot_be_made() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let script = format!("case \"$all\" in {HOLDS}) echo no >&2; exit 1 ;; esac");
    let mut program = lab.spied("repo", &script);
    let answer = Answer::new(&program.args(["clean", "--yes"]).output().unwrap());
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(lab.path("work").exists() && lab.has_branch("work"));
    let list = lab.run(&["list"]);
    assert!(!list.err.contains("stopped halfway"), "{list:?}");
    assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
}

#[test]
fn objects_that_git_removes_after_the_worktree_went() {
    // The first is the commit that holds the others, the second is one of them.
    for (object, is_removed) in [
        (
            "$(\"$real\" for-each-ref --format='%(objectname)' refs/treebroom)",
            true,
        ),
        ("$(\"$real\" rev-parse refs/heads/work)", false),
    ] {
        let lab = Lab::new();
        lab.squashed_worktree("work");
        let script = format!(
            "case \"$all\" in *' status '*) case \"$PWD\" in \\
             */.git/treebroom/*) once mark && {{ cd \"$root/repo/.git\"; oid={object}; rest=${{oid#??}}; \\
             mv \"objects/${{oid%\"$rest\"}}/$rest\" \"$root/lost\"; echo $oid > \"$root/oid\"; \\
             cd \"$OLDPWD\"; }} ;; esac ;; esac"
        );
        let mut program = lab.spied("repo", &script);
        let answer = Answer::new(&program.args(["clean", "--yes"]).output().unwrap());
        assert!(lab.path("lost").exists(), "{answer:?}");
        assert_eq!(lab.path("work").exists(), !is_removed, "{answer:?}");
        if is_removed {
            lab.git_in("repo", &["gc", "--quiet", "--prune=now"]);
            assert_eq!(lab.run(&["undo"]).code, Some(0));
            lab.git_in("work", &["log", "-1"]);
        } else {
            assert!(
                lab.has_branch("work") || answer.code == Some(1),
                "{answer:?}"
            );
        }
    }
}

#[test]
fn a_collection_of_garbage_that_is_under_way() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.write("repo/.git/gc.pid", "1 somewhere");
    let answer = lab.run(&["clean", "--yes"]);
    assert!(
        answer.err.contains("git is cleaning up the repository now"),
        "{answer:?}"
    );
    assert!(lab.path("work").exists());
    let old = std::time::SystemTime::now() - std::time::Duration::from_hours(24);
    let file = fs::File::options()
        .write(true)
        .open(lab.path("repo/.git/gc.pid"))
        .unwrap();
    file.set_modified(old).unwrap();
    assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
}

#[test]
fn a_history_that_is_read_wrongly_proves_nothing() {
    let lab = Lab::new();
    lab.fresh_worktree("work");
    lab.write("work/conf.txt", "mine\n");
    lab.commit("work", "mine");
    lab.write("repo/conf.txt", "theirs\n");
    lab.commit("repo", "theirs");
    let mine = lab.git_in("work", &["rev-parse", "HEAD:conf.txt"]);
    let theirs = lab.git_in("repo", &["rev-parse", "HEAD:conf.txt"]);
    let script = format!(
        "case \"$all\" in *' log --first-parent '*) \
         \"$real\" \"$@\" | perl -pe 's/{theirs}/{mine}/g'; exit ;; esac"
    );
    let answer = Answer::new(
        &lab.spied("repo", &script)
            .args(["list", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_ne!(answer.lines()[0]["status"], "done", "{answer:?}");
}
