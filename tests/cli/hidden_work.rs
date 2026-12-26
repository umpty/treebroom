//! Every form of work that exists nowhere else keeps its worktree, although
//! the branch itself is merged.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::{Duration, SystemTime};

use crate::lab::Lab;

/// A merged worktree that would go if the test did nothing to it.
fn merged() -> Lab {
    let lab = Lab::new();
    lab.squashed_worktree("work");
    lab.verdict("work").is_done();
    lab
}

#[track_caller]
fn stays(lab: &Lab, reason: &str) {
    lab.verdict("work").stays_because(reason);
    lab.survives("work");
}

#[test]
fn a_changed_file() {
    let lab = merged();
    lab.write("work/app.txt", "changed\n");
    stays(&lab, "1 file changed: app.txt");
}

#[test]
fn a_changed_file_that_looks_the_same_to_a_glance() {
    let lab = merged();
    let path = lab.path("work/conf.txt");
    // Old enough that git does not look at the content for safety.
    let time = SystemTime::now() - Duration::from_secs(5000);
    let set_time = || {
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(time).unwrap();
    };
    set_time();
    lab.git_in("work", &["update-index", "--refresh"]);
    let seconds = || {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let start = seconds();
    while seconds() < start + 2 {
        std::thread::sleep(Duration::from_millis(20));
    }
    lab.write("work/conf.txt", "fonc\n");
    set_time();
    for setting in [["core.trustctime", "false"], ["core.checkStat", "minimal"]] {
        lab.git_in("repo", &["config", setting[0], setting[1]]);
    }
    assert_eq!(lab.git_in("work", &["status", "--porcelain"]), "");
    stays(&lab, "1 file changed: conf.txt");
}

#[test]
fn a_staged_change_that_was_undone_in_the_file() {
    let lab = merged();
    lab.write("work/conf.txt", "staged\n");
    lab.git_in("work", &["add", "conf.txt"]);
    lab.write("work/conf.txt", "conf\n");
    stays(&lab, "1 file changed: conf.txt");
}

#[test]
fn a_file_that_git_does_not_know() {
    let lab = merged();
    lab.write("work/deep/er/notes.md", "mine\n");
    lab.git_in("repo", &["config", "status.showUntrackedFiles", "no"]);
    stays(&lab, "1 file not in git: deep/er/notes.md");
}

#[test]
fn ignored_files_made_by_hand() {
    for name in [".env", "data.db", "debug.log", "dist/app.js"] {
        let lab = merged();
        lab.write(&format!("work/{name}"), "only here\n");
        stays(
            &lab,
            &format!("1 file ignored by git and only here: {name}"),
        );
    }
}

#[test]
fn an_ignored_file_that_differs_from_the_first_worktree() {
    let lab = merged();
    lab.write("repo/.env", "A=1\n");
    lab.write("work/.env", "A=1\n");
    lab.verdict("work").is_done();
    lab.write("work/.env", "A=2\n");
    stays(&lab, "only here: .env");
}

#[test]
fn a_file_put_into_a_build_directory() {
    let lab = merged();
    lab.write("work/node_modules/left-pad/index.js", "x\n");
    lab.verdict("work").is_done();
    lab.write("work/node_modules/.env", "SECRET=1\n");
    stays(&lab, "only here: node_modules/.env");
}

#[test]
fn a_folder_that_a_build_did_not_make() {
    let lab = merged();
    lab.write("repo/build.gradle", "x\n");
    lab.write("repo/.gitignore", "build/\n");
    lab.commit("repo", "gradle");
    lab.fresh_worktree("app");
    lab.write("app/x.txt", "x\n");
    lab.commit("app", "x");
    lab.git_in("repo", &["merge", "--quiet", "--no-ff", "--no-edit", "app"]);
    lab.write("app/build/libs/app.jar", "jar\n");
    lab.verdict("app").is_done();
    lab.write("app/build/keystore/release.jks", "key\n");
    lab.verdict("app")
        .stays_because("only here: build/keystore/release.jks");
}

#[test]
fn what_a_filter_keeps_out_of_git() {
    let lab = Lab::new();
    lab.git_in(
        "repo",
        &["config", "filter.strip.clean", "grep -v '^output'"],
    );
    lab.git_in("repo", &["config", "filter.strip.smudge", "cat"]);
    lab.write("repo/.gitattributes", "*.nb filter=strip\n");
    lab.commit("repo", "attributes");
    lab.fresh_worktree("work");
    lab.write("work/a.nb", "code\n");
    lab.commit("work", "notebook");
    lab.git_in("work", &["push", "--quiet", "origin", "work"]);
    lab.squash("work");
    lab.verdict("work").is_done();
    lab.write("work/a.nb", "code\noutput of a long night\n");
    lab.git_in("work", &["add", "a.nb"]);
    assert_eq!(lab.git_in("work", &["status", "--porcelain"]), "");
    stays(
        &lab,
        "1 file with content that a filter keeps out of git: a.nb",
    );
}

#[test]
fn a_directory_that_only_has_the_name_of_a_build_directory() {
    let lab = merged();
    fs::remove_file(lab.path("work/package.json")).unwrap();
    lab.git_in("work", &["rm", "--quiet", "--cached", "package.json"]);
    lab.git_in("work", &["commit", "--quiet", "--amend", "--no-edit"]);
    lab.write("work/node_modules/mine.txt", "x\n");
    lab.verdict("work")
        .stays_because("only here: node_modules/mine.txt");
}

#[test]
fn files_that_git_was_told_not_to_look_at() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let lab = merged();
        lab.git_in("work", &["update-index", flag, "conf.txt"]);
        lab.verdict("work").is_done();
        lab.write("work/conf.txt", "mine\n");
        stays(&lab, "changed that git was told to skip: conf.txt");
    }
}

#[test]
fn a_sparse_checkout_is_not_a_change() {
    let lab = merged();
    lab.git_in("work", &["sparse-checkout", "set", "--no-cone", "/app.txt"]);
    assert!(!lab.path("work/conf.txt").exists());
    lab.verdict("work").is_done();
    lab.write("work/conf.txt", "mine\n");
    lab.verdict("work").stays_because("conf.txt");
}

#[test]
fn a_stash() {
    let lab = merged();
    lab.write("work/conf.txt", "stashed\n");
    lab.git_in("work", &["stash", "push", "--quiet"]);
    stays(&lab, "a stash was made in it");
    let lab = merged();
    lab.write("work/conf.txt", "stashed\n");
    lab.git_in(
        "work",
        &["stash", "push", "--quiet", "--message", "for: later"],
    );
    stays(&lab, "a stash was made in it");
}

#[test]
fn a_stash_on_a_detached_head() {
    let lab = merged();
    lab.git_in("work", &["checkout", "--quiet", "--detach"]);
    lab.write("work/conf.txt", "stashed\n");
    lab.git_in("work", &["stash", "push", "--quiet"]);
    lab.git_in("repo", &["branch", "--delete", "--force", "work"]);
    stays(&lab, "a stash was made in it");
}

#[test]
fn a_stash_on_a_branch_without_a_worktree() {
    let lab = Lab::new();
    lab.git_in("repo", &["checkout", "--quiet", "-b", "side"]);
    lab.write("repo/side.txt", "side\n");
    lab.commit("repo", "side");
    lab.write("repo/side.txt", "stashed\n");
    lab.git_in("repo", &["stash", "push", "--quiet"]);
    lab.git_in("repo", &["checkout", "--quiet", "main"]);
    lab.git_in(
        "repo",
        &["merge", "--quiet", "--no-ff", "--no-edit", "side"],
    );
    lab.verdict("side").stays_because("a stash was made on it");
}

#[test]
fn commits_on_a_detached_head() {
    let lab = merged();
    lab.git_in("work", &["checkout", "--quiet", "--detach"]);
    lab.write("work/more.txt", "more\n");
    lab.commit("work", "more");
    lab.git_in("repo", &["branch", "--delete", "--force", "work"]);
    stays(&lab, "on a detached head and in no branch");
}

#[test]
fn commits_that_a_detached_head_left_behind() {
    let lab = merged();
    lab.git_in("work", &["checkout", "--quiet", "--detach"]);
    lab.write("work/more.txt", "more\n");
    lab.commit("work", "more");
    lab.git_in("work", &["checkout", "--quiet", "work"]);
    stays(&lab, "is in no branch, and only this worktree leads to it");
}

#[test]
fn a_reference_of_its_own() {
    let lab = merged();
    lab.write("work/more.txt", "more\n");
    lab.commit("work", "more");
    lab.git_in("work", &["update-ref", "refs/worktree/mine", "HEAD"]);
    lab.git_in("work", &["reset", "--quiet", "--hard", "HEAD~1"]);
    stays(&lab, "is in no branch, and only this worktree leads to it");
}

#[test]
fn a_tag_that_only_the_worktree_has() {
    let lab = merged();
    lab.git_in(
        "work",
        &["tag", "--annotate", "--message", "words of mine", "mine"],
    );
    lab.git_in(
        "work",
        &["update-ref", "refs/worktree/mine", "refs/tags/mine"],
    );
    lab.git_in("work", &["tag", "--delete", "mine"]);
    stays(&lab, "references that only it has: refs/worktree/mine");
}

#[test]
fn commits_after_the_merge() {
    let lab = merged();
    lab.write("work/more.txt", "more\n");
    lab.commit("work", "more");
    lab.git_in("repo", &["fetch", "--quiet", "--prune"]);
    let verdict = lab.verdict("work");
    verdict.stays_because("3 commits not merged and only here, the remote branch is gone");
    lab.run(&["clean", "--yes"]);
    assert!(lab.path("work/more.txt").exists() && lab.has_branch("work"));
}

#[test]
fn an_operation_in_progress() {
    let conflict = |lab: &Lab| {
        lab.write("work/conf.txt", "theirs\n");
        lab.commit("work", "theirs");
        lab.git_in("work", &["branch", "other"]);
        lab.git_in("work", &["reset", "--quiet", "--hard", "HEAD~1"]);
        lab.write("work/conf.txt", "ours\n");
        lab.commit("work", "ours");
    };
    for (command, what) in [
        (&["rebase", "other"][..], "a rebase in progress"),
        (&["merge", "other"], "a merge in progress"),
        (&["cherry-pick", "other"], "a cherry-pick in progress"),
    ] {
        let lab = merged();
        conflict(&lab);
        lab.git_fails("work", command);
        lab.git_in("work", &["reset", "--quiet", "--hard"]);
        if command[0] != "rebase" {
            // The reset ended it. A real one is still there after this.
            lab.git_fails("work", command);
        }
        stays(&lab, what);
    }
}

#[test]
fn a_bisect_and_the_branch_it_returns_to() {
    let lab = merged();
    lab.git_in("work", &["bisect", "start", "HEAD", "HEAD~2"]);
    stays(&lab, "a bisect in progress");
    assert!(lab.has_branch("work"));
}

#[test]
fn a_branch_that_a_rebase_elsewhere_returns_to() {
    let lab = merged();
    lab.fresh_worktree("other");
    lab.git_in("repo", &["worktree", "remove", "work"]);
    lab.git_in("other", &["checkout", "--quiet", "work"]);
    lab.write("other/conf.txt", "ours\n");
    lab.commit("other", "ours");
    lab.write("repo/conf.txt", "theirs\n");
    lab.commit("repo", "theirs");
    lab.git_fails("other", &["rebase", "main"]);
    lab.git_in("repo", &["update-ref", "refs/heads/work", "main"]);
    lab.verdict("work")
        .stays_because("a rebase or bisect elsewhere goes back to the branch");
}

#[test]
fn a_branch_in_two_worktrees() {
    let lab = merged();
    lab.git_in(
        "repo",
        &["worktree", "add", "--quiet", "--force", "../second", "work"],
    );
    for name in ["work", "second"] {
        lab.verdict(name)
            .stays_because("its branch is checked out elsewhere too");
    }
    lab.run(&["clean", "--yes", "--forgotten", "--idle", "0"]);
    assert!(lab.has_branch("work"));
}

#[test]
fn another_repository_inside() {
    let lab = merged();
    lab.git_in("work", &["init", "--quiet", "linked"]);
    lab.write("work/linked/own.txt", "own\n");
    lab.commit("work/linked", "own");
    stays(&lab, "holds another repository: linked");
}

#[test]
fn another_repository_deep_in_a_build_directory() {
    let lab = merged();
    lab.git_in("work", &["init", "--quiet", "node_modules/a/b"]);
    stays(&lab, "holds another repository: node_modules/a/b");
}

#[test]
fn a_repository_inside_whatever_is_disposable() {
    let lab = merged();
    lab.git_in("work", &["init", "--quiet", "dist/pages"]);
    let verdict = lab.verdict_with("work", &["--disposable", "dist"]);
    verdict.stays_because("holds another repository: dist/pages");
}

fn with_submodule() -> Lab {
    let lab = Lab::new();
    lab.git(&lab.root, &["init", "--quiet", "--bare", "lib.git"]);
    lab.git(&lab.root, &["clone", "--quiet", "lib.git", "lib"]);
    lab.write("lib/lib.txt", "lib\n");
    lab.write("lib/.gitignore", ".env\n");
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
    lab.verdict("work").is_done();
    lab
}

#[test]
fn commits_in_a_submodule() {
    let lab = with_submodule();
    lab.git_in("work/lib", &["checkout", "--quiet", "-b", "own"]);
    lab.write("work/lib/own.txt", "own\n");
    lab.commit("work/lib", "own");
    lab.git_in("work", &["submodule", "--quiet", "update"]);
    stays(&lab, "submodule lib: 1 commit on no remote branch");
    lab.git_in(
        "work",
        &["submodule", "--quiet", "deinit", "--force", "lib"],
    );
    stays(&lab, "submodule lib: 1 commit on no remote branch");
}

#[test]
fn files_in_a_submodule() {
    let lab = with_submodule();
    lab.git_in("repo", &["config", "submodule.lib.ignore", "all"]);
    lab.write("work/lib/lib.txt", "changed\n");
    stays(&lab, "lib");
    lab.git_in("work/lib", &["checkout", "--quiet", "lib.txt"]);
    lab.verdict("work").is_done();
    lab.write("work/lib/.env", "A=1\n");
    stays(&lab, "1 file ignored by git and only here: lib/.env");
    fs::remove_file(lab.path("work/lib/.env")).unwrap();
    lab.git_in("work/lib", &["update-index", "--skip-worktree", "lib.txt"]);
    lab.write("work/lib/lib.txt", "changed\n");
    stays(&lab, "told to skip: lib/lib.txt");
}

#[test]
fn a_worktree_of_a_submodule() {
    let lab = with_submodule();
    lab.git_in(
        "work/lib",
        &["worktree", "add", "--quiet", "--detach", "../../libtree"],
    );
    lab.write("libtree/lib.txt", "unsaved\n");
    stays(&lab, "submodule lib: has a worktree of its own");
    lab.git_in("libtree", &["status"]);
}

#[test]
fn a_submodule_at_another_commit() {
    let lab = with_submodule();
    lab.write("lib/lib.txt", "newer\n");
    lab.commit("lib", "newer");
    lab.git_in("lib", &["push", "--quiet", "origin", "main"]);
    lab.git_in("work/lib", &["fetch", "--quiet", "origin"]);
    lab.git_in("work/lib", &["checkout", "--quiet", "origin/main"]);
    stays(&lab, "submodule lib: is at another commit");
    lab.git_in("work", &["add", "lib"]);
    stays(&lab, "1 file changed: lib");
}

#[test]
fn files_where_a_submodule_could_be() {
    let lab = with_submodule();
    lab.git_in(
        "work",
        &["submodule", "--quiet", "deinit", "--force", "lib"],
    );
    lab.verdict("work").is_done();
    lab.write("work/lib/mine.txt", "mine\n");
    stays(&lab, "1 file not in git: lib");
}

#[test]
fn a_stash_in_a_submodule() {
    let lab = with_submodule();
    lab.write("work/lib/lib.txt", "changed\n");
    lab.git_in("work/lib", &["stash", "push", "--quiet"]);
    stays(&lab, "on no remote branch");
}

/// Stands in for git-lfs: git stores a pointer, and the content lies in the
/// repository only when `store` does so.
fn with_large_file(attributes: &str, store: &str) -> Lab {
    let lab = Lab::new();
    let script = lab.path("clean.sh");
    let content = format!(
        "#!/bin/sh\nset -e\nf=$(mktemp)\ncat > \"$f\"\n\
         h=$( (sha256sum \"$f\" 2>/dev/null || shasum -a 256 \"$f\") | cut -c1-64)\n\
         s=$(($(wc -c < \"$f\")))\nd={}/repo/.git/lfs/objects/$(echo $h | cut -c1-2)/$(echo $h | cut -c3-4)\n\
         {store}\nrm -f \"$f\"\n\
         printf 'version https://git-lfs.github.com/spec/v1\\noid sha256:%s\\nsize %s\\n' $h $s\n",
        lab.root.display()
    );
    fs::write(&script, content).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    lab.git_in(
        "repo",
        &["config", "filter.lfs.clean", &script.to_string_lossy()],
    );
    lab.write(&format!("repo/{attributes}"), "*.bin filter=lfs -text\n");
    lab.write("repo/other.txt", "other\n");
    lab.commit("repo", "attributes");
    lab.fresh_worktree("work");
    lab.write("work/big.bin", "large content\n");
    lab.commit("work", "large");
    lab.git_in("work", &["push", "--quiet", "origin", "work"]);
    lab.squash("work");
    lab
}

#[test]
fn a_large_file_whose_content_is_nowhere_else() {
    let lab = with_large_file(".gitattributes", "");
    assert!(
        lab.git_in("work", &["show", "HEAD:big.bin"])
            .contains("oid sha256:")
    );
    stays(&lab, "1 file of LFS only here: big.bin");
}

#[test]
fn a_large_file_by_attributes_that_are_not_in_git() {
    let lab = with_large_file(".git/info/attributes", "");
    stays(&lab, "1 file of LFS only here: big.bin");
}

#[test]
fn a_large_file_that_the_repository_holds() {
    let lab = with_large_file(".gitattributes", "mkdir -p \"$d\"\ncp \"$f\" \"$d/$h\"");
    lab.verdict("work").is_done();
    assert_eq!(lab.run(&["clean", "--yes"]).code, Some(0));
    assert!(!lab.path("work").exists());
    assert!(lab.path("repo/.git/lfs/objects").exists());
    assert_eq!(lab.run(&["undo"]).code, Some(0));
    assert_eq!(lab.read("work/big.bin"), "large content\n");
}

#[test]
fn a_lock() {
    let lab = merged();
    lab.git_in(
        "repo",
        &["worktree", "lock", "--reason", "on a stick", "../work"],
    );
    stays(&lab, "locked: on a stick");
}

#[test]
fn a_program_that_uses_it() {
    let lab = merged();
    let mut sleeper = Command::new("sleep")
        .arg("300")
        .current_dir(lab.path("work"))
        .spawn()
        .unwrap();
    let verdict = lab.verdict("work");
    let answer = lab.run(&["clean", "--yes"]);
    let is_there = lab.path("work").exists();
    sleeper.kill().unwrap();
    sleeper.wait().unwrap();
    verdict.stays_because("in use by sleep");
    assert!(is_there, "{answer:?}");
}

#[test]
fn the_directory_the_user_is_in() {
    let lab = merged();
    for directory in ["work", "work/node_modules"] {
        fs::create_dir_all(lab.path(directory)).unwrap();
        let answer = lab.run_in(directory, &["clean", "--yes"]);
        assert!(answer.err.contains("nothing may go"), "{answer:?}");
        assert!(
            lab.run_in(directory, &["list"])
                .out
                .contains("in use by this command")
        );
    }
    lab.verdict("work").is_done();
}

#[test]
fn a_program_that_was_started_with_a_path_in_it() {
    let lab = merged();
    let mut editor = Command::new("sh")
        .args(["-c", "read line", "editor"])
        .arg(lab.path("work/app.txt"))
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let verdict = lab.verdict("work");
    editor.kill().unwrap();
    editor.wait().unwrap();
    verdict.stays_because("in use by");
}

#[test]
fn what_is_write_protected() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let lab = Lab::new();
    fs::create_dir(lab.path("around")).unwrap();
    let arguments = [
        "worktree",
        "add",
        "--quiet",
        "-b",
        "work",
        "../around/work",
        "main",
    ];
    lab.git_in("repo", &arguments);
    lab.write("around/work/x.txt", "x\n");
    lab.commit("around/work", "x");
    lab.git_in(
        "repo",
        &["merge", "--quiet", "--no-ff", "--no-edit", "work"],
    );
    lab.git_in("repo", &["branch", "side", "work"]);
    for (path, name, reason) in [
        (
            "around",
            "around/work",
            "the one around it is write protected",
        ),
        ("around/work", "around/work", "its directory or"),
        (
            "repo/.git",
            "around/work",
            "its repository is write protected",
        ),
        ("repo/.git", "side", "its repository is write protected"),
    ] {
        lab.verdict(name).is_done();
        let set = |mode| fs::set_permissions(lab.path(path), fs::Permissions::from_mode(mode));
        set(0o500).unwrap();
        let verdict = lab.verdict(name);
        set(0o755).unwrap();
        verdict.stays_because(reason);
    }
}

#[test]
fn a_directory_that_cannot_be_read() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let lab = merged();
    lab.write("work/closed/secret.txt", "x\n");
    let closed = lab.path("work/closed");
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    let verdict = lab.verdict("work");
    let answer = lab.run(&["clean", "--yes"]);
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
    verdict.stays_because("cannot be examined");
    assert!(lab.path("work/closed/secret.txt").exists(), "{answer:?}");
}

#[test]
fn a_branch_without_any_commit() {
    let lab = Lab::new();
    lab.fresh_worktree("work");
    lab.git_in("work", &["checkout", "--quiet", "--orphan", "empty"]);
    lab.git_in("work", &["rm", "-r", "--quiet", "--force", "."]);
    lab.verdict("work")
        .stays_because("its branch empty has no commit");
}
