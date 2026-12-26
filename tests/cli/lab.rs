//! Real repositories in a directory of their own, away from every setting of
//! the machine.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime};

use serde_json::Value;

pub(crate) struct Lab {
    folder: tempfile::TempDir,
    pub(crate) root: PathBuf,
}

/// What the program wrote and how it ended.
#[derive(Debug)]
pub(crate) struct Answer {
    pub(crate) code: Option<i32>,
    pub(crate) out: String,
    pub(crate) err: String,
}

impl Answer {
    pub(crate) fn new(output: &Output) -> Self {
        Self {
            code: output.status.code(),
            out: String::from_utf8_lossy(&output.stdout).into_owned(),
            err: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    pub(crate) fn lines(&self) -> Vec<Value> {
        let line = |line: &str| serde_json::from_str(line).expect("every line is JSON");
        self.out.lines().map(line).collect()
    }
}

/// One line of `list --json`.
#[derive(Debug, Clone)]
pub(crate) struct Verdict(pub(crate) Value);

impl Verdict {
    pub(crate) fn status(&self) -> &str {
        self.0["status"].as_str().expect("a status")
    }

    pub(crate) fn reasons(&self) -> String {
        let reasons = self.0["reasons"].as_array().expect("reasons");
        reasons
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("; ")
    }

    #[track_caller]
    pub(crate) fn stays_because(&self, reason: &str) {
        assert_eq!(self.0["removes_worktree"], false, "{self:?}");
        assert_eq!(self.0["removes_branch"], false, "{self:?}");
        assert!(self.reasons().contains(reason), "{reason}: {self:?}");
    }

    #[track_caller]
    pub(crate) fn is_done(&self) {
        assert_eq!(self.status(), "done", "{self:?}");
    }
}

impl Lab {
    /// A repository `repo` with a branch `main`, and a remote with the same.
    pub(crate) fn new() -> Self {
        let lab = Self::empty();
        lab.git(&lab.root, &["init", "--quiet", "--bare", "server.git"]);
        lab.git(&lab.root, &["clone", "--quiet", "server.git", "repo"]);
        let numbers: Vec<String> = (1..=40).map(|number| number.to_string()).collect();
        lab.write("repo/app.txt", numbers.join("\n") + "\n");
        lab.write("repo/conf.txt", "conf\n");
        lab.write("repo/package.json", "{}\n");
        lab.write(
            "repo/.gitignore",
            ".env\n*.log\ndata.db\nnode_modules/\nlinked/\ndist/\n",
        );
        lab.commit("repo", "start");
        lab.git_in("repo", &["push", "--quiet", "origin", "main"]);
        lab.git_in("repo", &["remote", "set-head", "origin", "main"]);
        lab
    }

    /// Only the settings, no repository.
    pub(crate) fn empty() -> Self {
        let folder = tempfile::tempdir().expect("a temporary directory");
        let root = folder
            .path()
            .canonicalize()
            .expect("it exists")
            .join("work");
        fs::create_dir(&root).expect("it is new");
        let lab = Self { folder, root };
        let settings = "[user]\n\tname = t\n\temail = t@example.invalid\n[init]\n\tdefaultBranch = main\n\
                        [protocol \"file\"]\n\tallow = always\n[advice]\n\tdetachedHead = false\n";
        fs::write(lab.settings(), settings).expect("it is new");
        lab
    }

    pub(crate) fn settings(&self) -> PathBuf {
        self.folder.path().join(".gitconfig")
    }

    pub(crate) fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    pub(crate) fn command(&self, program: impl AsRef<OsStr>, directory: &Path) -> Command {
        let mut command = Command::new(program);
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                command.env_remove(name);
            }
        }
        command
            .current_dir(directory)
            .env("HOME", self.folder.path())
            .env("XDG_CONFIG_HOME", self.folder.path())
            .env("GIT_CONFIG_GLOBAL", self.settings())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("NO_COLOR")
            .stdin(Stdio::null());
        command
    }

    #[track_caller]
    pub(crate) fn git(&self, directory: &Path, arguments: &[&str]) -> String {
        let output = self
            .command("git", directory)
            .args(arguments)
            .output()
            .expect("git runs");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "git {arguments:?}: {error}");
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned()
    }

    #[track_caller]
    pub(crate) fn git_in(&self, directory: &str, arguments: &[&str]) -> String {
        self.git(&self.path(directory), arguments)
    }

    /// Runs git where a failure is part of the story, such as a conflict.
    pub(crate) fn git_fails(&self, directory: &str, arguments: &[&str]) {
        let output = self
            .command("git", &self.path(directory))
            .args(arguments)
            .output();
        assert!(
            !output.expect("git runs").status.success(),
            "git {arguments:?}"
        );
    }

    pub(crate) fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().expect("a directory")).expect("it can be made");
        fs::write(path, content).expect("it can be written");
    }

    pub(crate) fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).expect("it can be read")
    }

    #[track_caller]
    pub(crate) fn commit(&self, directory: &str, message: &str) {
        self.git_in(directory, &["add", "--all"]);
        self.git_in(directory, &["commit", "--quiet", "--message", message]);
    }

    /// A worktree on a new branch of the same name with two pushed commits.
    #[track_caller]
    pub(crate) fn worktree(&self, name: &str) {
        self.fresh_worktree(name);
        self.write(&format!("{name}/{name}.txt"), "one\n");
        self.commit(name, "one");
        self.write(&format!("{name}/{name}.txt"), "one\ntwo\n");
        self.commit(name, "two");
        self.git_in(name, &["push", "--quiet", "--set-upstream", "origin", name]);
    }

    #[track_caller]
    pub(crate) fn fresh_worktree(&self, name: &str) {
        let path = format!("../{name}");
        self.git_in(
            "repo",
            &["worktree", "add", "--quiet", "-b", name, &path, "main"],
        );
    }

    #[track_caller]
    pub(crate) fn squash_locally(&self, name: &str) {
        self.git_in("repo", &["merge", "--quiet", "--squash", name]);
        self.git_in("repo", &["commit", "--quiet", "--message", "squashed"]);
    }

    /// Squashes a branch into main the way a hosting service does, and deletes
    /// it there.
    #[track_caller]
    pub(crate) fn squash(&self, name: &str) {
        self.squash_locally(name);
        self.git_in("repo", &["push", "--quiet", "origin", "main"]);
        self.git_in("repo", &["push", "--quiet", "origin", "--delete", name]);
    }

    /// A worktree whose work is merged by squash, so that only what a test
    /// adds can keep it.
    #[track_caller]
    pub(crate) fn squashed_worktree(&self, name: &str) {
        self.worktree(name);
        self.squash(name);
    }

    /// Makes a worktree look unused for this many days.
    pub(crate) fn age(&self, name: &str, days: u64) {
        let admin = self.path("repo/.git/worktrees").join(name);
        let time = SystemTime::now() - Duration::from_secs(days * 86_400);
        for file in [
            "index",
            "HEAD",
            "logs/HEAD",
            "gitdir",
            "reftable/tables.list",
        ] {
            if let Ok(file) = fs::File::options().write(true).open(admin.join(file)) {
                file.set_modified(time).expect("the time can be set");
            }
        }
    }

    pub(crate) fn run(&self, arguments: &[&str]) -> Answer {
        self.run_in("repo", arguments)
    }

    pub(crate) fn run_in(&self, directory: &str, arguments: &[&str]) -> Answer {
        let output = self
            .program(directory)
            .args(arguments)
            .output()
            .expect("it runs");
        Answer::new(&output)
    }

    pub(crate) fn program(&self, directory: &str) -> Command {
        self.command(env!("CARGO_BIN_EXE_treebroom"), &self.path(directory))
    }

    /// The program with a git that runs a script before every command. The words
    /// of the command are in `$all`, and the real git is `$real`.
    pub(crate) fn spied(&self, directory: &str, script: &str) -> Command {
        let folder = self.path("spy");
        let real = self.git(&self.root, &["--exec-path"]);
        let content = format!(
            "#!/bin/sh\nreal='{real}/git'\nroot='{}'\n\
             if [ \"$1\" = --exec-path ]; then echo '{}'; exit; fi\n\
             all=\" $* \"\nonce() {{ [ ! -e \"$root/$1\" ] && touch \"$root/$1\"; }}\n{script}\n\
             exec \"$real\" \"$@\"\n",
            self.root.display(),
            folder.display()
        );
        self.write("spy/git", content);
        let git = folder.join("git");
        fs::set_permissions(git, PermissionsExt::from_mode(0o755)).expect("it is there");
        let path = std::env::var("PATH").expect("a PATH");
        let mut program = self.program(directory);
        program.env("PATH", format!("{}:{path}", folder.display()));
        program
    }

    /// Everything that `list` says, whatever its exit code.
    #[track_caller]
    pub(crate) fn verdicts(&self, arguments: &[&str]) -> Vec<Verdict> {
        let mut all = vec!["list", "--json"];
        all.extend(arguments);
        self.run(&all).lines().into_iter().map(Verdict).collect()
    }

    #[track_caller]
    pub(crate) fn verdict(&self, name: &str) -> Verdict {
        self.verdict_with(name, &[])
    }

    /// The verdict on the worktree in this directory, or on the branch.
    #[track_caller]
    pub(crate) fn verdict_with(&self, name: &str, arguments: &[&str]) -> Verdict {
        let path = self.path(name).to_string_lossy().into_owned();
        let verdicts = self.verdicts(arguments);
        let known = |verdict: &&Verdict| {
            verdict.0["path"] == *path
                || (verdict.0["path"].is_null() && verdict.0["branch"] == name)
        };
        verdicts
            .iter()
            .find(known)
            .cloned()
            .unwrap_or_else(|| panic!("no {name} in {verdicts:?}"))
    }

    pub(crate) fn has_branch(&self, name: &str) -> bool {
        let name = format!("refs/heads/{name}");
        let mut git = self.command("git", &self.path("repo"));
        git.args(["show-ref", "--verify", "--quiet", &name]);
        git.status().expect("git runs").success()
    }

    /// Checks that a run removes nothing of it, however it is asked to.
    #[track_caller]
    pub(crate) fn survives(&self, name: &str) {
        let before = snapshot(&self.path(name));
        let had_branch = self.has_branch(name);
        self.run(&["clean", "--yes", "--forgotten", "--idle", "0"]);
        assert_eq!(snapshot(&self.path(name)), before);
        assert_eq!(self.has_branch(name), had_branch);
    }
}

/// Every path below a directory with its kind, permissions, time and content.
pub(crate) fn snapshot(root: &Path) -> Vec<(PathBuf, String)> {
    use std::os::unix::fs::MetadataExt;
    let mut all = Vec::new();
    let mut waiting = vec![root.to_owned()];
    while let Some(path) = waiting.pop() {
        let metadata =
            fs::symlink_metadata(&path).unwrap_or_else(|error| panic!("{path:?}: {error}"));
        let content = if metadata.is_dir() {
            let entries = fs::read_dir(&path).expect("it can be read");
            waiting.extend(entries.map(|entry| entry.expect("it can be read").path()));
            String::new()
        } else if metadata.is_symlink() {
            format!("{:?}", fs::read_link(&path).expect("it is a link"))
        } else {
            let content = fs::read(&path).expect("it can be read");
            format!(
                "{} {}",
                metadata.mtime_nsec(),
                String::from_utf8_lossy(&content)
            )
        };
        let name = path.strip_prefix(root).expect("it is below").to_owned();
        all.push((name, format!("{:o} {content}", metadata.mode())));
    }
    all.sort();
    all
}
