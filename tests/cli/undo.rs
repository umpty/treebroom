//! What was removed comes back as it was.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

use crate::lab::{Lab, snapshot};

/// A merged worktree with everything that may go with it.
fn furnished() -> Lab {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.write("repo/.env", "SAME=1\n");
    lab.write("work/.env", "SAME=1\n");
    lab.write("work/debug.log", "log\n");
    symlink("app.txt", lab.path("work/data.db")).unwrap();
    lab.git_in(
        "work",
        &["config", "branch.work.description", "a = b\nsecond line"],
    );
    lab
}

const CLEAN: [&str; 4] = ["clean", "--yes", "--disposable", "*.log"];

#[test]
fn a_worktree_with_its_branch() {
    let lab = furnished();
    let files = snapshot(&lab.path("work"));
    let admin = snapshot(&lab.path("repo/.git/worktrees/work"));
    let log = lab.read("repo/.git/logs/refs/heads/work");
    let refs = lab.git_in("repo", &["for-each-ref"]);
    let config = lab.git_in("repo", &["config", "--local", "--list"]);

    let answer = lab.run(&CLEAN);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(!lab.path("work").exists() && !lab.has_branch("work"));
    assert!(!lab.git_in("repo", &["worktree", "list"]).contains("work ["));
    assert!(
        !lab.git_in("repo", &["config", "--local", "--list"])
            .contains("branch.work")
    );

    let answer = lab.run(&["undo"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(snapshot(&lab.path("work")), files);
    assert_eq!(snapshot(&lab.path("repo/.git/worktrees/work")), admin);
    assert_eq!(lab.read("repo/.git/logs/refs/heads/work"), log);
    assert_eq!(lab.git_in("repo", &["for-each-ref"]), refs);
    let sorted = |text: String| {
        let mut lines: Vec<_> = text.lines().map(str::to_owned).collect();
        lines.sort();
        lines
    };
    assert_eq!(
        sorted(lab.git_in("repo", &["config", "--local", "--list"])),
        sorted(config)
    );
    assert_eq!(lab.git_in("work", &["status", "--porcelain"]), "");
    lab.git_in("repo", &["fsck", "--strict"]);
}

#[test]
fn every_commit_survives_a_collection_of_garbage() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.write("work/draft.txt", "draft\n");
    lab.commit("work", "draft");
    let draft = lab.git_in("work", &["rev-parse", "HEAD"]);
    lab.git_in("work", &["reset", "--quiet", "--hard", "HEAD~1"]);
    lab.squash("work");
    let tip = lab.git_in("work", &["rev-parse", "HEAD"]);
    assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
    lab.git_in("repo", &["reflog", "expire", "--expire=now", "--all"]);
    lab.git_in("repo", &["gc", "--quiet", "--prune=now"]);
    lab.git_in("repo", &["worktree", "prune", "--expire", "now"]);
    assert_eq!(lab.run(&["undo"]).code, Some(0));
    assert_eq!(lab.git_in("work", &["rev-parse", "HEAD"]), tip);
    assert_eq!(
        lab.git_in("work", &["show", &format!("{draft}:draft.txt")]),
        "draft"
    );
}

#[test]
fn a_branch_without_a_worktree() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.git_in("repo", &["worktree", "remove", "work"]);
    let commit = lab.git_in("repo", &["rev-parse", "work"]);
    let answer = lab.run(&["clean", "--yes"]);
    assert!(answer.out.contains("removed branch work"), "{answer:?}");
    assert!(!lab.has_branch("work"));
    lab.run(&["undo"]);
    assert_eq!(lab.git_in("repo", &["rev-parse", "work"]), commit);
    assert_eq!(
        lab.git_in("repo", &["config", "branch.work.merge"]),
        "refs/heads/work"
    );
}

#[test]
fn only_what_a_build_makes_again_is_deleted_at_once() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.write("work/node_modules/a/index.js", vec![b'x'; 17 << 20]);
    fs::set_permissions(
        lab.path("work/node_modules/a"),
        fs::Permissions::from_mode(0o500),
    )
    .unwrap();
    let plan = lab.run(&["clean", "--dry-run"]);
    assert!(
        plan.out.contains("deleted at once: node_modules "),
        "{plan:?}"
    );
    let answer = lab.run(&["clean", "--yes", "--json"]);
    let line = &answer.lines()[0];
    assert_eq!(line["action"], "removed");
    assert!(line["freed"].as_u64().unwrap() >= 17 << 20, "{line}");
    let answer = lab.run(&["undo"]);
    assert!(
        answer
            .err
            .contains("not kept, build again in ../work [work]: node_modules"),
        "{answer:?}"
    );
    assert!(!lab.path("work/node_modules").exists());
    assert_eq!(lab.read("work/work.txt"), "one\ntwo\n");
}

#[test]
fn a_worktree_with_a_submodule() {
    let lab = Lab::new();
    lab.git(&lab.root, &["init", "--quiet", "--bare", "lib.git"]);
    lab.git(&lab.root, &["clone", "--quiet", "lib.git", "lib"]);
    lab.write("lib/lib.txt", "lib\n");
    lab.commit("lib", "lib");
    lab.git_in("lib", &["push", "--quiet", "origin", "main"]);
    let url = lab.path("lib.git");
    lab.git_in(
        "repo",
        &["submodule", "--quiet", "add", &url.to_string_lossy(), "lib"],
    );
    lab.commit("repo", "add lib");
    lab.squashed_worktree("work");
    lab.git_in("work", &["submodule", "--quiet", "update", "--init"]);
    let answer = lab.run(&["clean", "--yes"]);
    assert!(!lab.path("work").exists(), "{answer:?}");
    assert_eq!(lab.run(&["undo"]).code, Some(0));
    assert_eq!(lab.git_in("work/lib", &["status", "--porcelain"]), "");
    assert_eq!(lab.read("work/lib/lib.txt"), "lib\n");
}

#[test]
fn forgotten_worktrees_go_and_their_branches_stay() {
    let lab = Lab::new();
    lab.worktree("work");
    lab.git_in("work", &["checkout", "--quiet", "--detach", "work"]);
    lab.worktree("side");
    for name in ["work", "side"] {
        lab.age(name, 50);
        let verdict = lab.verdict(name);
        assert_eq!(verdict.status(), "forgotten", "{verdict:?}");
        assert!(verdict.reasons().contains("unused for 50 days"));
    }
    let answer = lab.run(&["clean", "--yes"]);
    assert!(answer.err.contains("nothing may go"), "{answer:?}");
    let answer = lab.run(&["clean", "--yes", "--forgotten"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    for name in ["work", "side"] {
        assert!(!lab.path(name).exists() && lab.has_branch(name));
    }
    assert_eq!(lab.run(&["undo"]).code, Some(0));
    assert!(lab.path("work").exists() && lab.path("side").exists());
}

#[test]
fn a_place_or_name_that_is_taken_again() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.run(&["clean", "--yes"]);
    lab.write("work/other.txt", "other\n");
    let answer = lab.run(&["undo"]);
    assert_eq!(answer.code, Some(1));
    assert!(
        answer.err.contains("exists again, move it away first"),
        "{answer:?}"
    );
    assert!(!lab.has_branch("work"));
    fs::remove_dir_all(lab.path("work")).unwrap();
    lab.git_in("repo", &["branch", "work", "main"]);
    let answer = lab.run(&["undo"]);
    assert!(
        answer
            .err
            .contains("a newer branch is named work too, rename it first"),
        "{answer:?}"
    );
    lab.git_in("repo", &["branch", "-m", "work", "newer"]);
    fs::create_dir(lab.path("elsewhere")).unwrap();
    lab.git_in(
        "repo",
        &["worktree", "add", "--quiet", "../elsewhere/work", "newer"],
    );
    let answer = lab.run(&["undo"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    for name in ["work", "elsewhere/work"] {
        assert_eq!(lab.git_in(name, &["status", "--porcelain"]), "", "{name}");
    }
    assert_eq!(lab.git_in("work", &["branch", "--show-current"]), "work");
    assert_eq!(
        lab.git_in("elsewhere/work", &["branch", "--show-current"]),
        "newer"
    );
}

#[test]
fn a_branch_that_is_checked_out_again() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let commit = lab.git_in("work", &["rev-parse", "HEAD"]);
    lab.run(&["clean", "--yes"]);
    lab.git_in(
        "repo",
        &[
            "worktree", "add", "--quiet", "-b", "work", "../newer", &commit,
        ],
    );
    let answer = lab.run(&["undo"]);
    assert!(
        answer.err.contains("work too and is checked out"),
        "{answer:?}"
    );
    assert!(!lab.path("work").exists());
}

#[test]
fn a_worktree_with_relative_paths() {
    let lab = Lab::new();
    // Older versions of git do not know the setting and write absolute paths.
    lab.git_in("repo", &["config", "worktree.useRelativePaths", "true"]);
    lab.squashed_worktree("work");
    let files = snapshot(&lab.path("work"));
    assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
    assert_eq!(lab.run(&["undo"]).code, Some(0));
    assert_eq!(snapshot(&lab.path("work")), files);
    assert_eq!(lab.git_in("work", &["status", "--porcelain"]), "");
}

#[test]
fn a_repository_that_moved_since() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.run(&["clean", "--yes"]);
    fs::rename(lab.path("repo"), lab.path("moved")).unwrap();
    let answer = lab.run_in("moved", &["undo"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(lab.git_in("work", &["status", "--porcelain"]), "");
}

#[test]
#[cfg(target_os = "linux")]
fn a_worktree_on_another_file_system() {
    use std::os::unix::fs::MetadataExt;
    let lab = Lab::new();
    let other = tempfile::tempdir_in("/dev/shm").unwrap();
    let device = |path: &std::path::Path| fs::metadata(path).unwrap().dev();
    assert_ne!(
        device(other.path()),
        device(&lab.root),
        "the test needs two file systems"
    );
    let path = other.path().join("work");
    let name = path.to_str().unwrap();
    lab.git_in(
        "repo",
        &["worktree", "add", "--quiet", "-b", "work", name, "main"],
    );
    fs::write(path.join("x.txt"), "x\n").unwrap();
    lab.git(&path, &["add", "x.txt"]);
    lab.git(&path, &["commit", "--quiet", "--message", "x"]);
    lab.git_in(
        "repo",
        &["merge", "--quiet", "--no-ff", "--no-edit", "work"],
    );
    let before = snapshot(&path);
    for step in [&["undo"][..], &["empty", "--yes"]] {
        assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
        assert!(!path.exists());
        assert_eq!(fs::read_dir(other.path()).unwrap().count(), 1);
        assert_eq!(lab.run(step).code, Some(0));
        if step[0] == "undo" {
            assert_eq!(snapshot(&path), before);
        }
    }
    assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
}

/// Looks for the part of what is kept for undo with this end of its name.
fn kept(lab: &Lab, kind: &str) -> std::path::PathBuf {
    let entries = fs::read_dir(lab.path("repo/.git/treebroom")).unwrap();
    let mut paths = entries.map(|entry| entry.unwrap().path());
    paths
        .find(|path| path.extension().is_some_and(|end| end == kind))
        .unwrap()
}

#[test]
fn a_run_that_was_killed_at_any_step() {
    // The states between two steps, made by undoing the later ones by hand.
    for step in 0..4 {
        let lab = furnished();
        lab.git_in("work", &["checkout", "--quiet", "--detach"]);
        lab.git_in("work", &["checkout", "--quiet", "work"]);
        let files = snapshot(&lab.path("work"));
        let admin = snapshot(&lab.path("repo/.git/worktrees/work"));
        lab.run(&CLEAN);
        let record = kept(&lab, "json");
        let content = fs::read_to_string(&record).unwrap();
        fs::write(&record, content.replace("\"kept\"", "\"removing\"")).unwrap();
        if step < 3 {
            let head = content.split("\"commit\":\"").nth(1).unwrap()[..40].to_owned();
            lab.git_in("repo", &["branch", "work", &head]);
        }
        if step < 2 {
            fs::rename(kept(&lab, "files"), lab.path("work")).unwrap();
        }
        if step < 1 {
            fs::create_dir_all(lab.path("repo/.git/worktrees")).unwrap();
            fs::rename(kept(&lab, "admin"), lab.path("repo/.git/worktrees/work")).unwrap();
        }
        // What git does to a repository on its own, only at once.
        lab.git_in("repo", &["worktree", "prune", "--expire", "now"]);
        lab.git_in("repo", &["gc", "--quiet", "--prune=now"]);
        let answer = lab.run(&["list"]);
        let hint = "a run was stopped halfway, bring back";
        assert!(answer.err.contains(hint), "{answer:?}");
        let command = answer
            .err
            .lines()
            .find_map(|line| line.split_once("with: "))
            .unwrap()
            .1;
        assert_eq!(lab.run(&["empty", "--yes"]).code, Some(1));
        let words: Vec<&str> = command.split(' ').collect();
        let answer = lab.run(&words[1..]);
        assert_eq!(answer.code, Some(0), "step {step}: {answer:?}");
        assert_eq!(snapshot(&lab.path("work")), files);
        if step > 0 {
            // Before that git itself went through its logs.
            assert_eq!(snapshot(&lab.path("repo/.git/worktrees/work")), admin);
        }
        assert_eq!(lab.git_in("work", &["status", "--porcelain"]), "");
        assert_eq!(lab.git_in("repo", &["for-each-ref", "refs/treebroom"]), "");
    }
}

#[test]
fn entries_that_are_no_worktree_are_in_nobodys_way() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let add_strays = || {
        lab.write("repo/.git/worktrees/.DS_Store", "x");
        lab.write("repo/.git/worktrees/other/logs/HEAD", "x");
        fs::create_dir_all(lab.path("repo/.git/worktrees/work/logs")).unwrap();
    };
    add_strays();
    assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
    assert!(!lab.path("work").exists());
    add_strays();
    let answer = lab.run(&["undo"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(lab.git_in("work", &["status", "--porcelain"]), "");
    assert!(lab.path("repo/.git/worktrees/work/gitdir").exists());
}

#[test]
fn a_bad_record_hides_no_good_one() {
    let lab = Lab::new();
    lab.squashed_worktree("one");
    lab.squashed_worktree("two");
    lab.run(&["clean", "--yes"]);
    let folder = lab.path("repo/.git/treebroom");
    let run = kept(&lab, "json").file_name().unwrap().to_str().unwrap()[..15].to_owned();
    let bad = folder.join("20200101-000000.1.json");
    // Another version may have another form.
    fs::write(&bad, "{\"version\":2,\"time\":\"later\"}").unwrap();
    lab.squashed_worktree("three");
    lab.verdict("three")
        .stays_because("a record of an earlier run cannot be read");
    let answer = lab.run(&["clean", "--yes", "--undo-days", "0"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer
            .err
            .contains("written by another version of treebroom"),
        "{answer:?}"
    );
    assert!(lab.path("three").exists());
    let answer = lab.run(&["undo", "--run", &run]);
    assert!(
        lab.path("one").exists() && lab.path("two").exists(),
        "{answer:?}"
    );
    assert_eq!(answer.code, Some(1));
    assert!(bad.exists());
}

#[test]
fn a_reference_of_its_own_comes_back() {
    let lab = Lab::new();
    lab.worktree("work");
    let old = lab.git_in("work", &["rev-parse", "HEAD"]);
    lab.git_in("work", &["update-ref", "refs/worktree/mine", "HEAD"]);
    lab.git_in(
        "work",
        &["commit", "--quiet", "--amend", "--message", "other words"],
    );
    lab.git_in("work", &["push", "--quiet", "--force"]);
    lab.squash("work");
    lab.git_in(
        "work",
        &[
            "reflog",
            "expire",
            "--expire=now",
            "--expire-unreachable=now",
            "--all",
        ],
    );
    fs::remove_file(lab.path("repo/.git/worktrees/work/ORIG_HEAD")).ok();
    lab.git_in("repo", &["fetch", "--quiet", "--prune"]);
    let answer = lab.run(&["clean", "--yes"]);
    assert!(!lab.path("work").exists(), "{answer:?}");
    lab.git_in("repo", &["gc", "--quiet", "--prune=now"]);
    assert_eq!(lab.run(&["undo"]).code, Some(0));
    assert_eq!(
        lab.git_in("work", &["rev-parse", "refs/worktree/mine^{commit}"]),
        old
    );
    lab.git_in("work", &["log", "-1", "refs/worktree/mine"]);
}

#[test]
fn the_log_of_a_branch_and_its_commits() {
    for form in ["files", "reftable"] {
        let lab = Lab::empty();
        let format = format!("--ref-format={form}");
        let mut git = lab.command("git", &lab.root);
        if !git
            .args(["init", "--quiet", &format, "repo"])
            .output()
            .unwrap()
            .status
            .success()
        {
            // This git is older than the option.
            lab.git(&lab.root, &["init", "--quiet", "repo"]);
        }
        lab.write("repo/app.txt", "x\n");
        lab.commit("repo", "start");
        lab.git_in("repo", &["checkout", "--quiet", "-b", "side"]);
        lab.write("repo/draft.txt", "draft\n");
        lab.commit("repo", "draft");
        let draft = lab.git_in("repo", &["rev-parse", "HEAD"]);
        lab.write("repo/draft.txt", "good\n");
        lab.git_in(
            "repo",
            &[
                "commit",
                "--quiet",
                "--all",
                "--amend",
                "--message",
                "it's good",
            ],
        );
        lab.git_in("repo", &["checkout", "--quiet", "main"]);
        lab.git_in(
            "repo",
            &["merge", "--quiet", "--no-ff", "--no-edit", "side"],
        );
        let show = [
            "log",
            "-g",
            "--date=raw",
            "--format=%H %gn %ge %gd %gs",
            "side",
            "--",
        ];
        let log = lab.git_in("repo", &show);
        assert_eq!(log.lines().count(), 3);
        assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
        assert!(!lab.has_branch("side"));
        lab.git_in(
            "repo",
            &[
                "reflog",
                "expire",
                "--expire=now",
                "--expire-unreachable=now",
                "--all",
            ],
        );
        lab.git_in("repo", &["gc", "--quiet", "--prune=now"]);
        let answer = lab.run(&["undo"]);
        assert_eq!(answer.code, Some(0), "{answer:?}");
        assert!(lab.git_in("repo", &show).ends_with(&log), "{form}: {log}");
        assert_eq!(
            lab.git_in("repo", &["show", &format!("{draft}:draft.txt")]),
            "draft"
        );
        assert_eq!(
            lab.git_in("repo", &["branch", "--format=%(refname:short)"]),
            "main\nside"
        );
    }
}

#[test]
fn a_setting_without_a_value() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let config = lab.read("repo/.git/config");
    let config = config.replace("[branch \"work\"]\n", "[branch \"work\"]\n\trebase\n");
    lab.write("repo/.git/config", config);
    let get = ["config", "--type=bool", "branch.work.rebase"];
    assert_eq!(lab.git_in("repo", &get), "true");
    lab.run(&["clean", "--yes"]);
    lab.run(&["undo"]);
    assert_eq!(lab.git_in("repo", &get), "true");
}

/// Changes a field in the only record.
fn set(lab: &Lab, field: &str, value: serde_json::Value) {
    let path = kept(lab, "json");
    let mut record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    record[field] = value;
    fs::write(path, record.to_string()).unwrap();
}

const DAY: u64 = 86_400;

fn now() -> u64 {
    let now = std::time::SystemTime::now();
    now.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

fn copies(lab: &Lab) -> usize {
    lab.run(&["undo", "--list"]).out.lines().count()
}

#[test]
fn an_old_copy_goes_only_when_two_runs_find_it_old() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.run(&["clean", "--yes"]);
    set(&lab, "time", (now() - 40 * DAY).into());
    // The first one could have a wrong clock.
    for _ in 0..2 {
        let answer = lab.run(&["clean", "--yes"]);
        assert_eq!((copies(&lab), answer.out.as_str()), (1, ""), "{answer:?}");
    }
    // The clock was ahead when it was found, and is right again.
    set(
        &lab,
        "due",
        serde_json::json!({"time": now() + 100 * DAY, "days": 30}),
    );
    lab.run(&["clean", "--yes"]);
    assert_eq!(copies(&lab), 1);
    set(
        &lab,
        "due",
        serde_json::json!({"time": now() - 2 * DAY, "days": 30}),
    );
    let answer = lab.run(&["clean", "--dry-run"]);
    let line = "deleted for good: ../work [work], removed 40 days ago";
    assert!(answer.out.contains(line), "{answer:?}");
    let lines = lab.run(&["clean", "--dry-run", "--json"]).lines();
    let (action, branch) = (&lines[0]["action"], &lines[0]["branch"]);
    assert_eq!((action, branch), (&"would_delete".into(), &"work".into()));
    let answer = lab.run(&["clean", "--yes"]);
    let deleted = "deleted ../work [work]\n";
    assert_eq!(
        (copies(&lab), answer.out.as_str()),
        (0, deleted),
        "{answer:?}"
    );
}

#[test]
fn a_clock_that_is_right_again_starts_over() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.run(&["clean", "--yes"]);
    // A run with a clock that was ahead found a new copy old.
    set(
        &lab,
        "due",
        serde_json::json!({"time": now() - 2 * DAY, "days": 30}),
    );
    lab.run(&["clean", "--yes"]);
    // Later the clock is ahead once more.
    set(&lab, "time", (now() - 40 * DAY).into());
    let answer = lab.run(&["clean", "--yes"]);
    assert_eq!(copies(&lab), 1, "{answer:?}");
}

#[test]
fn emptying_by_age_without_a_question_does_not_trust_one_clock() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.run(&["clean", "--yes"]);
    // This is how a new copy looks to a clock that is ahead.
    set(&lab, "time", (now() - 40 * DAY).into());
    let arguments = ["empty", "--older-than", "7", "--yes"];
    for _ in 0..2 {
        let answer = lab.run(&arguments);
        assert_eq!(copies(&lab), 1, "{answer:?}");
        let hint = "1 item can go when a run a day later finds the same age";
        assert!(answer.err.contains(hint), "{answer:?}");
        // A run that asks for more days in between does not start it over.
        lab.run(&["empty", "--older-than", "60", "--yes"]);
    }
    set(
        &lab,
        "due",
        serde_json::json!({"time": now() - 2 * DAY, "days": 7}),
    );
    // A week is not a month.
    lab.run(&["empty", "--older-than", "30", "--yes"]);
    assert_eq!(copies(&lab), 1);
    set(
        &lab,
        "due",
        serde_json::json!({"time": now() - 2 * DAY, "days": 7}),
    );
    let answer = lab.run(&arguments);
    assert_eq!(copies(&lab), 0, "{answer:?}");
}

#[test]
fn the_last_run_is_not_the_one_before_it() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.run(&["clean", "--yes"]);
    let bad = lab.path("repo/.git/treebroom/29990101-000000.1.json");
    fs::write(&bad, "{}").unwrap();
    let answer = lab.run(&["undo"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer.err.contains("the last run is 29990101-000000"),
        "{answer:?}"
    );
    assert!(!lab.path("work").exists());
    let run = kept_run(&lab);
    lab.run(&["undo", "--run", &run]);
    assert!(lab.path("work").exists());
}

/// The name of the run that a readable record belongs to.
fn kept_run(lab: &Lab) -> String {
    let line = &lab.run(&["undo", "--list", "--json"]).lines()[0];
    line["run"].as_str().unwrap().to_owned()
}

#[test]
fn a_newer_worktree_in_the_place_of_a_killed_one() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let files = snapshot(&lab.path("work"));
    let head = lab.git_in("work", &["rev-parse", "HEAD"]);
    lab.run(&["clean", "--yes"]);
    // Killed after what git keeps went, and before the files did.
    set(&lab, "state", "removing".into());
    lab.git_in("repo", &["branch", "work", &head]);
    fs::rename(kept(&lab, "files"), lab.path("old")).unwrap();
    let arguments = [
        "worktree", "add", "--quiet", "-b", "newer", "../work", "main",
    ];
    lab.git_in("repo", &arguments);
    lab.write("work/unsaved.txt", "unsaved\n");
    let newer = snapshot(&lab.path("work"));
    let answer = lab.run(&["undo"]);
    assert_eq!(snapshot(&lab.path("work")), newer, "{answer:?}");
    assert_eq!(lab.git_in("work", &["branch", "--show-current"]), "newer");
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert_eq!(lab.run(&["undo", "--dry-run"]).code, Some(1));
    // The message tells the way out.
    let place = answer
        .err
        .lines()
        .next()
        .unwrap()
        .rsplit(' ')
        .next()
        .unwrap();
    fs::rename(lab.path("old"), place).unwrap();
    lab.git_in("repo", &["worktree", "move", "work", "../moved"]);
    let answer = lab.run(&["undo"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(lab.git_in("work", &["branch", "--show-current"]), "work");
    assert_eq!(lab.git_in("work", &["status", "--porcelain"]), "");
    assert_eq!(snapshot(&lab.path("work")).len(), files.len());
    assert_eq!(lab.git_in("moved", &["branch", "--show-current"]), "newer");
}

#[test]
fn an_undo_that_cannot_work_changes_nothing() {
    type Change = fn(&Lab);
    let changes: [(Change, &str); 4] = [
        (|lab| lab.write("work/mine.txt", "mine\n"), "exists again"),
        (
            |lab| _ = lab.git_in("repo", &["branch", "work", "main"]),
            "a newer branch is named work too",
        ),
        (
            |lab| fs::remove_dir_all(kept(lab, "files")).unwrap(),
            "a disk may be missing",
        ),
        (
            |lab| fs::remove_dir_all(kept(lab, "admin")).unwrap(),
            "what git kept of it is gone",
        ),
    ];
    for (change, reason) in changes {
        let lab = Lab::new();
        lab.squashed_worktree("work");
        lab.run(&["clean", "--yes"]);
        change(&lab);
        lab.write("repo/.git/treebroom/lock", "");
        let before = snapshot(&lab.root);
        let refs = lab.git_in("repo", &["for-each-ref"]);
        for arguments in [&["undo", "--dry-run"][..], &["undo"]] {
            let answer = lab.run(arguments);
            assert_eq!(answer.code, Some(1), "{answer:?}");
            assert!(answer.err.contains(reason), "{reason}: {answer:?}");
            assert_eq!(lab.git_in("repo", &["for-each-ref"]), refs);
        }
        let names = |all: &[(std::path::PathBuf, String)]| {
            all.iter().map(|(path, _)| path.clone()).collect::<Vec<_>>()
        };
        assert_eq!(names(&snapshot(&lab.root)), names(&before), "{reason}");
    }
}

#[test]
fn a_small_build_directory_comes_back() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.write("work/node_modules/a/patched.js", "mine\n");
    let plan = lab.run(&["clean", "--dry-run"]);
    assert!(!plan.out.contains("deleted at once"), "{plan:?}");
    assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
    assert!(!lab.path("work").exists());
    lab.run(&["undo"]);
    assert_eq!(lab.read("work/node_modules/a/patched.js"), "mine\n");
}

#[test]
fn a_record_of_another_version_is_left_alone() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.run(&["clean", "--yes"]);
    let folder = lab.path("repo/.git/treebroom");
    let entries = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().path());
    let record = entries
        .into_iter()
        .find(|path| path.extension().is_some_and(|end| end == "json"));
    let record = record.unwrap();
    let content = fs::read_to_string(&record).unwrap();
    for wrong in [
        content.replace("\"version\":1", "\"version\":2"),
        "nonsense".to_owned(),
    ] {
        fs::write(&record, &wrong).unwrap();
        let before = snapshot(&folder);
        for arguments in [
            &["undo"][..],
            &["empty", "--yes"],
            &["clean", "--yes", "--undo-days", "0"],
        ] {
            let answer = lab.run(arguments);
            assert_eq!(answer.code, Some(1), "{answer:?}");
            assert!(answer.err.contains(".1.json"), "{answer:?}");
        }
        assert_eq!(snapshot(&folder), before);
    }
}

#[test]
fn what_a_killed_run_left_before_its_record_goes() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.run(&["clean", "--yes"]);
    let strays = [
        "20250101-000000.1.log",
        "20250101-000000.1.copy",
        ".record-x",
    ];
    for name in strays {
        lab.write(&format!("repo/.git/treebroom/{name}"), "x");
    }
    lab.write("repo/.git/treebroom/20250101-000000.1.files/mine.txt", "x");
    assert_eq!(lab.run(&["undo"]).code, Some(0));
    let mut left: Vec<_> = fs::read_dir(lab.path("repo/.git/treebroom"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["20250101-000000.1.files", "lock"]);
}

#[test]
fn an_undo_that_was_killed_goes_on() {
    let lab = furnished();
    let log = lab.read("repo/.git/logs/refs/heads/work");
    let commit = lab.git_in("work", &["rev-parse", "HEAD"]);
    lab.run(&CLEAN);
    // The first step of an undo, and nothing after it.
    let message = "branch: brought back by treebroom";
    let nothing = "0".repeat(40);
    let arguments = [
        "update-ref",
        "--create-reflog",
        "-m",
        message,
        "refs/heads/work",
        &commit,
        &nothing,
    ];
    lab.git_in("repo", &arguments);
    assert_eq!(lab.run(&["undo"]).code, Some(0));
    assert_eq!(lab.read("repo/.git/logs/refs/heads/work"), log);
    assert_eq!(
        lab.git_in("repo", &["config", "branch.work.description"]),
        "a = b\nsecond line"
    );
    assert_eq!(lab.git_in("work", &["status", "--porcelain"]), "");
}

#[test]
fn emptying_is_for_good() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let head = lab.git_in("work", &["rev-parse", "HEAD"]);
    lab.run(&["clean", "--yes"]);
    let answer = lab.run(&["empty", "--dry-run"]);
    assert!(
        answer.out.contains("would delete ../work [work]"),
        "{answer:?}"
    );
    let answer = lab.run(&["empty", "--yes", "--older-than", "1"]);
    assert_eq!((answer.code, answer.out.as_str()), (Some(0), ""));
    assert_eq!(lab.run(&["undo", "--list", "--json"]).lines().len(), 1);
    let answer = lab.run(&["empty", "--yes", "--json"]);
    assert_eq!(answer.lines()[0]["action"], "deleted");
    assert_eq!(lab.run(&["undo"]).code, Some(1));
    assert_eq!(lab.git_in("repo", &["for-each-ref", "refs/treebroom"]), "");
    let left: Vec<_> = fs::read_dir(lab.path("repo/.git/treebroom"))
        .unwrap()
        .collect();
    assert_eq!(left.len(), 1, "{left:?}");
    lab.git_in("repo", &["reflog", "expire", "--expire=now", "--all"]);
    lab.git_in("repo", &["gc", "--quiet", "--prune=now"]);
    lab.git_fails("repo", &["cat-file", "-e", &head]);
}

#[test]
fn a_deletion_that_was_killed_goes_on_and_is_never_undone() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.run(&["clean", "--yes"]);
    let folder = lab.path("repo/.git/treebroom");
    for entry in fs::read_dir(&folder).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|end| end == "json") {
            let content = fs::read_to_string(&path).unwrap();
            fs::write(&path, content.replace("\"kept\"", "\"deleting\"")).unwrap();
        }
    }
    let answer = lab.run(&["undo"]);
    assert_eq!(answer.code, Some(1));
    assert!(answer.err.contains("already being deleted"), "{answer:?}");
    assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
}

#[test]
fn old_copies_go_with_the_next_run() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.run(&["clean", "--yes"]);
    assert!(lab.run(&["clean", "--yes"]).err.contains("nothing may go"));
    let answer = lab.run(&["clean", "--dry-run", "--undo-days", "0"]);
    assert!(
        answer
            .err
            .contains("delete 1 item for good that went more than 0 days ago"),
        "{answer:?}"
    );
    assert_eq!(lab.run(&["undo", "--list"]).out.lines().count(), 1);
    lab.run(&["clean", "--yes", "--undo-days", "0"]);
    assert_eq!(lab.run(&["undo", "--list"]).out, "");
}

#[test]
fn an_older_run_by_its_name() {
    let lab = Lab::new();
    lab.squashed_worktree("one");
    lab.run(&["clean", "--yes"]);
    let run = lab.run(&["undo", "--list", "--json"]).lines()[0]["run"]
        .as_str()
        .unwrap()
        .to_owned();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    lab.squashed_worktree("two");
    lab.run(&["clean", "--yes"]);
    let answer = lab.run(&["undo", "--dry-run"]);
    assert_eq!(answer.out, "would restore ../two [two]\n");
    assert_eq!(lab.run(&["undo", "--run", &run]).code, Some(0));
    assert!(lab.path("one").exists() && !lab.path("two").exists());
    let answer = lab.run(&["undo", "--run", "nope"]);
    assert_eq!(answer.code, Some(1));
    assert!(answer.err.contains("there is no run nope here"));
}

#[test]
fn two_runs_at_once_do_not_mix() {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    let folder = lab.path("repo/.git/treebroom");
    fs::create_dir(&folder).unwrap();
    let lock = fs::File::create(folder.join("lock")).unwrap();
    lock.lock().unwrap();
    for arguments in [&["clean", "--yes"][..], &["undo"]] {
        let answer = lab.run(arguments);
        assert_eq!(answer.code, Some(1), "{answer:?}");
    }
    assert!(
        lab.run(&["clean", "--yes"])
            .err
            .contains("another treebroom is at work")
    );
    assert!(lab.path("work").exists());
}

/// A merged worktree on another file system, in a directory that a test can take
/// away like a disk.
#[cfg(target_os = "linux")]
struct Disk {
    folder: tempfile::TempDir,
}

#[cfg(target_os = "linux")]
impl Disk {
    fn new(lab: &Lab) -> Self {
        let folder = tempfile::tempdir_in("/dev/shm").unwrap();
        let disk = Self { folder };
        fs::create_dir(disk.path("disk")).unwrap();
        let path = disk.path("disk/work");
        let name = path.to_str().unwrap();
        lab.git_in(
            "repo",
            &["worktree", "add", "--quiet", "-b", "work", name, "main"],
        );
        fs::write(path.join("x.txt"), "x\n").unwrap();
        lab.git(&path, &["add", "x.txt"]);
        lab.git(&path, &["commit", "--quiet", "--message", "x"]);
        lab.git(&path, &["update-ref", "refs/worktree/mine", "HEAD"]);
        lab.git_in(
            "repo",
            &["merge", "--quiet", "--no-ff", "--no-edit", "work"],
        );
        disk
    }

    fn path(&self, path: &str) -> std::path::PathBuf {
        self.folder.path().join(path)
    }

    fn unmount(&self) {
        fs::rename(self.path("disk"), self.path("away")).unwrap();
    }

    fn mount(&self) {
        fs::rename(self.path("away"), self.path("disk")).unwrap();
    }
}

#[test]
#[cfg(target_os = "linux")]
fn an_undo_while_the_disk_is_missing_costs_nothing() {
    let lab = Lab::new();
    let disk = Disk::new(&lab);
    let work = disk.path("disk/work");
    let files = snapshot(&work);
    let admin = snapshot(&lab.path("repo/.git/worktrees/work"));
    assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
    disk.unmount();
    // Neither the undo nor what git does afterwards may cost anything.
    let answers = [lab.run(&["undo"]), lab.run(&["undo", "--dry-run"])];
    lab.git_in("repo", &["worktree", "prune", "--expire", "now"]);
    lab.git_in("repo", &["gc", "--quiet", "--prune=now"]);
    disk.mount();
    let answer = lab.run(&["undo"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(snapshot(&work), files);
    assert_eq!(snapshot(&lab.path("repo/.git/worktrees/work")), admin);
    assert_eq!(lab.git(&work, &["status", "--porcelain"]), "");
    lab.git(&work, &["log", "-1", "refs/worktree/mine"]);
    for answer in answers {
        assert_eq!(answer.code, Some(1), "{answer:?}");
        assert!(answer.err.contains("a disk may be missing"), "{answer:?}");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn a_copy_on_a_disk_that_is_missing_is_not_deleted() {
    for state in ["kept", "deleting"] {
        let lab = Lab::new();
        let disk = Disk::new(&lab);
        assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
        set(&lab, "state", state.into());
        disk.unmount();
        let answer = lab.run(&["empty", "--yes"]);
        assert_eq!(answer.code, Some(1), "{answer:?}");
        assert!(
            answer.err.contains("is not there, its disk may be missing"),
            "{answer:?}"
        );
        assert!(kept(&lab, "json").exists());
        disk.mount();
        assert_eq!(lab.run(&["empty", "--yes"]).code, Some(0));
        assert_eq!(fs::read_dir(disk.path("disk")).unwrap().count(), 0);
    }
}
