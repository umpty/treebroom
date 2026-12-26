//! What counts as merged, and what does not.

use crate::lab::Lab;

#[test]
fn a_real_merge() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.git_in(
        "repo",
        &["merge", "--quiet", "--no-ff", "--no-edit", "work"],
    );
    let verdict = lab.verdict("work");
    verdict.is_done();
    assert_eq!(verdict.reasons(), "merged into main");
}

#[test]
fn a_fast_forward() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.git_in("repo", &["merge", "--quiet", "--ff-only", "work"]);
    lab.verdict("work").is_done();
}

#[test]
fn a_new_branch_is_not_a_merged_one() {
    let lab = Lab::new();
    lab.fresh_worktree("work");
    lab.git_in("repo", &["branch", "side"]);
    for name in ["work", "side"] {
        let verdict = lab.verdict(name);
        verdict.stays_because("new, no commits of its own yet");
        assert_eq!(verdict.status(), "keep");
    }
    lab.age("work", 40);
    let verdict = lab.verdict("work");
    verdict.is_done();
    assert!(
        verdict
            .reasons()
            .contains("no commits of its own, unused for 40 days")
    );
}

#[test]
fn a_squash() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let commit = lab.git_in("repo", &["rev-parse", "main"]);
    let verdict = lab.verdict("work");
    verdict.is_done();
    let reason = format!("all of it is in origin/main since {}", &commit[..9]);
    assert_eq!(verdict.reasons(), reason);
}

#[test]
fn a_squash_that_main_has_built_on() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let commit = lab.git_in("repo", &["rev-parse", "main"]);
    lab.write("repo/work.txt", "all different now\n");
    lab.commit("repo", "rework");
    lab.git_in("repo", &["rm", "--quiet", "work.txt"]);
    lab.commit("repo", "drop");
    let verdict = lab.verdict("work");
    verdict.is_done();
    let reason = format!(
        "came into main with {} and changed there later",
        &commit[..9]
    );
    assert!(verdict.reasons().contains(&reason), "{verdict:?}");
}

#[test]
fn a_squash_into_files_that_others_changed_too() {
    let lab = Lab::new();
    lab.fresh_worktree("work");
    let text = lab.read("work/app.txt");
    lab.write("work/app.txt", text.replace("\n30\n", "\nthirty\n"));
    lab.commit("work", "thirty");
    lab.git_in("work", &["push", "--quiet", "origin", "work"]);
    lab.write("repo/app.txt", text.replace("\n3\n", "\nthree\n"));
    lab.commit("repo", "three");
    lab.squash("work");
    lab.verdict("work").is_done();
}

#[test]
fn a_rebase() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.write("work/deep/er/x.txt", "x\n");
    lab.commit("work", "deep");
    lab.write("repo/other.txt", "other\n");
    lab.commit("repo", "other");
    lab.git_in("repo", &["cherry-pick", "work~2", "work~1", "work"]);
    lab.verdict("work").is_done();
}

#[test]
fn a_squash_after_main_was_merged_into_the_branch() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.write("repo/other.txt", "other\n");
    lab.commit("repo", "other");
    lab.git_in("work", &["merge", "--quiet", "--no-edit", "main"]);
    lab.write("work/work.txt", "three\n");
    lab.commit("work", "three");
    lab.squash("work");
    lab.verdict("work").is_done();
}

#[test]
fn a_deleted_and_a_renamed_file() {
    let lab = Lab::new();
    lab.fresh_worktree("work");
    lab.git_in("work", &["rm", "--quiet", "conf.txt"]);
    lab.git_in("work", &["mv", "app.txt", "moved.txt"]);
    lab.commit("work", "move");
    lab.git_in("work", &["push", "--quiet", "origin", "work"]);
    lab.verdict("work").stays_because("not merged");
    lab.squash("work");
    lab.verdict("work").is_done();
}

#[test]
fn spaces_that_differ_are_a_difference() {
    let lab = Lab::new();
    lab.fresh_worktree("work");
    lab.write("work/code.py", "if a:\n    b\n    c\n");
    lab.commit("work", "code");
    lab.git_in("repo", &["merge", "--quiet", "--squash", "work"]);
    lab.write("repo/code.py", "if a:\n    b\nc\n");
    lab.commit("repo", "squashed");
    let commit = lab.git_in("repo", &["rev-parse", "main"]);
    let verdict = lab.verdict("work");
    assert_eq!(verdict.status(), "unsure");
    let reason = format!(
        "{} of main changed the same files, but code.py is not the same",
        &commit[..9]
    );
    verdict.stays_because(&reason);
}

#[test]
fn a_part_that_was_left_out() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.write("work/second.txt", "second\n");
    lab.commit("work", "second");
    lab.git_in("repo", &["checkout", "work", "--", "work.txt"]);
    lab.commit("repo", "work");
    let verdict = lab.verdict("work");
    verdict.stays_because("not merged");
    lab.write("repo/second.txt", "other\n");
    lab.write("repo/work.txt", "one\ntwo\nthree\n");
    lab.commit("repo", "both");
    assert_eq!(lab.verdict("work").status(), "unsure");
}

#[test]
fn a_matching_name_and_message_prove_nothing() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.git_in(
        "repo",
        &[
            "commit",
            "--quiet",
            "--allow-empty",
            "--message",
            "Merge branch 'work'",
        ],
    );
    lab.git_in("repo", &["push", "--quiet", "origin", "--delete", "work"]);
    lab.verdict("work")
        .stays_because("2 commits not merged and only here, the remote branch is gone");
}

#[test]
fn a_change_that_undoes_main_is_not_merged() {
    let lab = Lab::new();
    lab.write("repo/conf.txt", "newer\n");
    lab.commit("repo", "newer");
    lab.fresh_worktree("work");
    lab.write("work/conf.txt", "conf\n");
    lab.commit("work", "back to how it was");
    lab.verdict("work").stays_because("not merged");
}

#[test]
fn going_back_to_an_older_state_is_not_merged() {
    let lab = Lab::new();
    // Work that began earlier makes the program read the older history.
    lab.worktree("older");
    for text in ["middle\n", "newer\n"] {
        lab.write("repo/conf.txt", text);
        lab.commit("repo", text.trim());
    }
    lab.fresh_worktree("work");
    lab.write("work/conf.txt", "middle\n");
    lab.commit("work", "back to the middle");
    lab.write("repo/other.txt", "other\n");
    lab.commit("repo", "other");
    lab.verdict("work").stays_because("not merged");
}

#[test]
fn another_change_to_the_same_file_is_not_merged() {
    let lab = Lab::new();
    lab.fresh_worktree("work");
    let text = lab.read("work/app.txt");
    lab.write("work/app.txt", text.replace("\n30\n", "\nthirty\n"));
    lab.commit("work", "thirty");
    lab.write("repo/app.txt", text.replace("\n3\n", "\nthree\n"));
    lab.commit("repo", "three");
    assert_eq!(lab.verdict("work").status(), "unsure");
}

#[test]
fn commits_that_undo_each_other_are_not_certain() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.git_in("work", &["revert", "--no-edit", "HEAD", "HEAD~1"]);
    let verdict = lab.verdict("work");
    assert_eq!(verdict.status(), "unsure");
    verdict.stays_because("its commits undo each other");
}

#[test]
fn a_merge_rule_in_the_attributes_proves_nothing() {
    let lab = Lab::new();
    lab.write("repo/.gitattributes", "conf.txt merge=ours\n");
    lab.commit("repo", "attributes");
    lab.git_in("repo", &["config", "merge.ours.driver", "true"]);
    lab.fresh_worktree("work");
    lab.write("work/conf.txt", "mine\n");
    lab.commit("work", "mine");
    lab.write("repo/conf.txt", "theirs\n");
    lab.commit("repo", "theirs");
    lab.git_in("repo", &["merge", "--quiet", "--squash", "work"]);
    assert_eq!(lab.verdict("work").status(), "unsure");
}

#[test]
fn a_replaced_commit_proves_nothing() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.git_in("repo", &["replace", "--graft", "main", "work"]);
    lab.verdict("work").stays_because("not merged");
    let lab = Lab::new();
    lab.worktree("work");
    let (main, work) = (
        lab.git_in("repo", &["rev-parse", "main"]),
        lab.git_in("repo", &["rev-parse", "work"]),
    );
    lab.write("repo/.git/info/grafts", format!("{main} {work}\n"));
    let answer = lab.run(&["clean", "--yes"]);
    assert_eq!(answer.code, Some(1));
    assert!(
        answer.err.contains("info/grafts") && lab.has_branch("work"),
        "{answer:?}"
    );
}

#[test]
fn a_changed_mode_is_a_change() {
    let lab = Lab::new();
    lab.fresh_worktree("work");
    lab.git_in("work", &["update-index", "--chmod=+x", "conf.txt"]);
    lab.git_in("work", &["commit", "--quiet", "--message", "mode"]);
    lab.git_in("work", &["checkout", "--quiet", "."]);
    lab.write("repo/conf.txt", "conf\nmore\n");
    lab.commit("repo", "more");
    assert_ne!(lab.verdict("work").status(), "done");
    lab.git_in("repo", &["merge", "--quiet", "--squash", "work"]);
    lab.git_in("repo", &["commit", "--quiet", "--message", "squashed"]);
    lab.verdict("work").is_done();
}

#[test]
fn a_branch_of_another_history() {
    let lab = Lab::new();
    lab.fresh_worktree("work");
    lab.git_in("work", &["checkout", "--quiet", "--orphan", "pages"]);
    lab.git_in("work", &["rm", "-r", "--quiet", "--force", "."]);
    lab.write("work/index.html", "page\n");
    lab.commit("work", "page");
    lab.verdict("work").stays_because("not merged");
    lab.write("repo/index.html", "page\n");
    lab.commit("repo", "page");
    lab.verdict("work").is_done();
}

#[test]
fn a_shallow_clone() {
    let lab = Lab::new();
    for number in 0..5 {
        lab.write("repo/conf.txt", format!("{number}\n"));
        lab.commit("repo", "step");
    }
    lab.worktree("work");
    lab.git_in("repo", &["push", "--quiet", "origin", "main"]);
    let url = format!("file://{}", lab.path("server.git").display());
    lab.git(
        &lab.root,
        &[
            "clone",
            "--quiet",
            "--depth",
            "1",
            "--no-single-branch",
            &url,
            "shallow",
        ],
    );
    lab.git_in("shallow", &["branch", "side", "origin/work"]);
    let answer = lab.run_in("shallow", &["list", "--json"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    let lines = answer.lines();
    assert_eq!(
        (lines.len(), &lines[0]["removes_branch"]),
        (1, &false.into()),
        "{answer:?}"
    );
}

#[test]
fn a_partial_clone_fetches_nothing() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.git_in("server.git", &["config", "uploadpack.allowFilter", "true"]);
    lab.git_in(
        "server.git",
        &["config", "uploadpack.allowAnySha1InWant", "true"],
    );
    let url = format!("file://{}", lab.path("server.git").display());
    lab.git(
        &lab.root,
        &["clone", "--quiet", "--filter=blob:none", &url, "partial"],
    );
    lab.git_in("partial", &["branch", "side", "origin/work"]);
    let count = |lab: &Lab| lab.git_in("partial", &["count-objects", "-v"]);
    let before = count(&lab);
    let answer = lab.run_in("partial", &["list", "--json"]);
    assert_eq!(count(&lab), before);
    assert!(
        !answer.out.contains("\"removes_branch\":true"),
        "{answer:?}"
    );
}

#[test]
fn a_missing_object_only_hides_what_needs_it() {
    let lab = Lab::new();
    lab.fresh_worktree("work");
    let text = lab.read("work/app.txt");
    lab.write("work/app.txt", text.replace("\n30\n", "\nthirty\n"));
    lab.commit("work", "thirty");
    lab.git_in("work", &["push", "--quiet", "origin", "work"]);
    lab.write("repo/app.txt", text.replace("\n3\n", "\nthree\n"));
    lab.commit("repo", "three");
    lab.squash_locally("work");
    lab.git_in("repo", &["push", "--quiet", "origin", "main"]);
    lab.git_in("server.git", &["config", "uploadpack.allowFilter", "true"]);
    let url = format!("file://{}", lab.path("server.git").display());
    lab.git(
        &lab.root,
        &["clone", "--quiet", "--filter=blob:none", &url, "partial"],
    );
    lab.git_in("partial", &["branch", "side", "origin/work"]);
    lab.git_in("partial", &["checkout", "--quiet", "-b", "easy"]);
    lab.write("partial/easy.txt", "easy\n");
    lab.commit("partial", "easy");
    lab.git_in("partial", &["checkout", "--quiet", "main"]);
    lab.git_in(
        "partial",
        &["merge", "--quiet", "--no-ff", "--no-edit", "easy"],
    );
    let answer = lab.run_in("partial", &["list", "--json"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    let status = |name: &str| {
        let lines = answer.lines();
        lines.iter().find(|line| line["branch"] == name).unwrap()["status"].clone()
    };
    assert_eq!(
        (status("easy"), status("side")),
        ("done".into(), "unsure".into())
    );
    let reason = "the content of app.txt is not here to compare";
    assert!(answer.out.contains(reason), "{answer:?}");
    assert!(!answer.out.contains("is not the same"), "{answer:?}");
}

#[test]
fn another_base() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.git_in("repo", &["checkout", "--quiet", "-b", "next"]);
    lab.git_in(
        "repo",
        &["merge", "--quiet", "--no-ff", "--no-edit", "work"],
    );
    lab.verdict("work").stays_because("not merged");
    lab.verdict_with("work", &["--base", "next"]).is_done();
    lab.git_in("repo", &["config", "--add", "treebroom.base", "next"]);
    lab.verdict("work").is_done();
    let answer = lab.run(&["list", "--base", "nope"]);
    assert_eq!(answer.code, Some(1));
    assert!(answer.err.contains("has no branch nope"), "{answer:?}");
}

#[test]
fn what_a_colleague_merged_proves_nothing() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.git(&lab.root, &["clone", "--quiet", "server.git", "theirs"]);
    lab.git_in(
        "theirs",
        &["merge", "--quiet", "--no-ff", "--no-edit", "origin/work"],
    );
    lab.git_in("repo", &["remote", "add", "colleague", "../theirs"]);
    lab.git_in("repo", &["fetch", "--quiet", "colleague"]);
    lab.verdict("work").stays_because("not merged");
    lab.verdict_with("work", &["--base", "colleague/main"])
        .is_done();
    lab.git_in("repo", &["remote", "rename", "colleague", "upstream"]);
    lab.verdict("work").is_done();
}

#[test]
fn a_worktree_of_a_long_lived_branch_is_never_forgotten() {
    let lab = Lab::new();
    lab.git_in(
        "repo",
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "staging",
            "../staging",
            "main",
        ],
    );
    lab.age("staging", 400);
    lab.verdict("staging").stays_because("a long-lived branch");
    lab.run(&["clean", "--yes", "--forgotten"]);
    assert!(lab.path("staging").exists());
}

#[test]
fn long_lived_branches_stay() {
    let lab = Lab::new();
    for name in ["develop", "release/1.0", "staging", "mine/a"] {
        lab.git_in("repo", &["branch", name]);
        lab.git_in("repo", &["checkout", "--quiet", name]);
        lab.write("repo/x.txt", name);
        lab.commit("repo", name);
        lab.git_in("repo", &["checkout", "--quiet", "main"]);
        lab.git_in(
            "repo",
            &["merge", "--quiet", "--no-edit", "-X", "theirs", name],
        );
    }
    for name in ["release/1.0", "staging"] {
        lab.verdict(name).stays_because("a long-lived branch");
    }
    lab.verdict_with("mine/a", &["--keep", "mine/*"])
        .stays_because("a long-lived branch");
    lab.git_in("repo", &["config", "treebroom.keep", "mine/*"]);
    lab.verdict("mine/a").stays_because("a long-lived branch");
    assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
    for name in ["main", "develop", "release/1.0", "staging", "mine/a"] {
        assert!(lab.has_branch(name), "{name}");
    }
}

#[test]
fn another_name_for_a_branch_is_left_alone() {
    let lab = Lab::new();
    lab.git_in(
        "repo",
        &["symbolic-ref", "refs/heads/alias", "refs/heads/main"],
    );
    assert!(lab.verdicts(&[]).is_empty());
    lab.run(&["clean", "--yes", "--idle", "0"]);
    assert!(lab.has_branch("main") && lab.has_branch("alias"));
}

#[test]
fn a_repository_without_a_branch_to_compare_with() {
    let lab = Lab::empty();
    lab.git(
        &lab.root,
        &["init", "--quiet", "--initial-branch", "own", "repo"],
    );
    lab.git_in(
        "repo",
        &["commit", "--quiet", "--allow-empty", "--message", "x"],
    );
    lab.git_in("repo", &["branch", "side"]);
    lab.verdict("side").stays_because("name one with --base");
    lab.verdict_with("side", &["--base", "own", "--idle", "0"])
        .is_done();
}
