# Brief

| Field | Value |
|---|---|
| Size | tool |
| Blueprint | [cli.md](https://github.com/umpty/handbook/blob/main/blueprints/cli.md) |
| Stack | rust |
| Owner | ssl |

## Problem

Git worktrees are quick to make and stay behind. After some months there are dozens over many repositories, each with its own `node_modules` or `target`, and next to them the branches of everything that was ever merged. Git itself does not tell which of them are done: a branch that was squashed or rebased on merging looks unmerged forever. And the tools that do tell look at `git status`, so they delete what it does not show: an `.env`, a local database, a file marked `skip-worktree`, a commit in a submodule.

## Users

Developers who work on several branches at once, by hand or with tools that make a worktree for every task. They know git and are at home in a terminal.

## Prior art

Each tool was run in a container on the same repository with 13 worktrees. In 11 of them everything was squashed onto `main` and the remote branch deleted, and 9 of those held something that `git status` does not show. In one the squash had another indentation than the branch, and one had a commit after the squash. "Lost" is what no longer existed anywhere after the run that the tool offers for this.

| Tool | Used or read | Gets right | Gets wrong | We take |
|---|---|---|---|---|
| worktrunk 0.85.1, `wt step prune` | Used | Fast, sees a squash by content, keeps the commit after the squash | Removed 11 worktrees with their branches. Lost: an `.env`, a database, edits in `assume-unchanged` and `skip-worktree` files, a repository in an ignored directory, and a commit in a submodule after warning about it. No undo | Merged is proven by content |
| wtsweep, July 2026 | Used | Works on a directory of repositories, a clear verdict for each worktree | Lost the same, except the submodule, and removed the branch whose indentation differed. | One verdict per worktree, with its reason |
| stalewood 0.1.6 | Used | Never lost anything here | Saw none of the squashes and removed one worktree, the one with a stash | Broken worktrees are listed too |
| bonsai, August 2026 | Used | Protects everything that is not on a remote | Saw none of the squashes without the command line of GitHub, so nothing could go | A plan that is checked again before it is carried out |
| git-delete-merged-branches 7 | Used | Careful with branches, three levels of effort | Leaves every branch with a worktree alone. Proves with patch ids, which ignore white space | |
| git-trim 0.4.4 | Used | Good overview of branches | Leaves worktrees alone, and called the branch whose indentation differed merged | |
| `git worktree prune` | Used | Part of git | Only removes entries whose directory is gone, also when they hold staged changes or the only reference to a commit | |

## What makes this one worth using

1. It looks for work in every place where it can hide, not only where `git status` looks, and names what it found. What it cannot examine stays.
2. Merged by squash or rebase is proven by content, byte by byte, and called unsure when it looks merged and is not the same.
3. Everything it removes can be brought back for 30 days, exactly as it was: files, index, logs, branch and its settings. Only directories that a build makes again are not kept.

## Stack

Rust: it ships as one binary to people without a toolchain and has to start instantly ([stack.md](https://github.com/umpty/handbook/blob/main/stack.md), step 3). The work on repositories is done by the git of the user, because only that reads every format and setting the same way. A library for git was ruled out for that reason, and Python because of the installation.

## Scope

- `treebroom list` judges every worktree and branch in the repositories under some directories, with reasons, sizes and build directories, as text or JSON.
- `treebroom clean` removes what is done after a plan and a question, on request also clean worktrees that nobody used for long.
- `treebroom undo` brings a run back, `treebroom empty` deletes the copies for good.

## Non goals

- Making, switching or managing worktrees.
- Asking a hosting service about pull requests, or fetching. What is not in the repository is not known.
- Deleting branches on a remote.
- Removing something that holds work, whatever the option. `git worktree remove --force` exists.
- Listing submodules as repositories of their own.
- Windows, see Deviations.

## Updates

One command installs and updates it on Linux and macOS, with the umpty installer or Homebrew. What is kept for undo is stored in each repository under `.git/treebroom`, with a version in every record. A record of another version is left alone and hides no other, and nothing is removed from that repository, because undo would not be complete.

## Budgets

Measured on Linux workers of GitHub, and on a busy Apple M4 Max for macOS. Most of the time goes into starting git, which takes several times as long on macOS.

| Budget | Target | Measured by |
|---|---|---|
| Start, 99th percentile of 200 runs of `--version` | under 50 ms | `cargo bench` |
| `list` on 200 worktrees in 10 repositories, warm cache | under 2 s on Linux, under 6 s on macOS | `cargo bench` |
| Resident memory of that `list` | under 100 MB, without the `lsof` of macOS, which takes more | `cargo bench`, on Linux |

## Entry points

| Input | Defended against |
|---|---|
| Arguments | Parsed into types before anything is read |
| Repositories | Git refuses one that belongs to another user. Hooks, file system monitors and merge drivers from the settings do not run, replaced commits and grafts are not believed. Filters such as LFS do run, as with every `git status`. Nothing is fetched, also not by a partial clone |
| Environment | Variables of git that point to another repository, index or object store are removed |
| Names of files and branches | Any bytes. Shown as a word of a shell, with escapes for everything that a terminal acts on or does not show. Exact in JSON |
| Directories | Symbolic links are not followed. A mounted file system inside a worktree keeps it, also a mounted directory of the same file system on Linux. So do directories of another user, which could not be deleted |
| Records of earlier runs | Read from the repository of the user, and trusted as far as that |

## When it changes files

- **It changes under the program.** Every worktree is examined again right before it goes and once more after it was renamed away, where nobody works in it any more. A difference puts it back. A branch is only deleted while it points to the commit that was judged.
- **It is killed.** Nothing is copied or deleted before the record of the removal is on disk, and both halves of a worktree move by one rename each. What git keeps moves first and comes back last, because git forgets it when the files are missing. Every state between two steps is one that `undo` finishes, also after `git worktree prune` and `git gc`, and the next run says so with the command.
- **It cannot be undone right now.** A disk is missing, or something else has the place. `undo` checks all of that before the first change and says what is in the way, so a later one still works.
- **Git cleans up at the same time.** Nothing is removed while `git gc` is running, and the commits that are kept are looked up again before anything goes. A base branch that was reset since the plan stops the removal.
- **The clock is wrong.** A copy is only deleted by its age when two runs a day apart find it too old.
- **It runs twice.** A lock per repository.
- **Another file system.** A worktree that is not on the file system of its repository is kept next to its old place, in a directory that starts with `.treebroom-`.
- **What is lost.** Directories that a build makes again. They need the right name next to the right project file, or the tag for cache directories. A file directly in them that the build does not make is treated as work, and so is a folder in `build`, `bin`, `obj` and `vendor` that it does not make. Up to 16 MiB they are kept for undo.
- **What is not seen.** A program in a container or of another user that uses a worktree. On macOS the virtual machine of Docker has files of every folder it ever shared open, so it is no evidence and is left out. A file made by hand deeper inside a build directory. The versions between the first commit of a branch and its squashed result, once the undo copy is gone.

## Choices

- **Work means the last copy.** A commit that is reachable from a branch that stays is not lost with its worktree, so a clean worktree on an unmerged branch may go with `--forgotten`, and the branch stays.
- **Ignored files are work** unless they are the same as in the first worktree, empty, or made by a build. This keeps more than people expect at first. `--disposable` and the setting `treebroom.disposable` name what may go.
- **A stash keeps the worktree** it was made in, although git would not lose it: it says that something is unfinished.
- **A reference holds the commits.** `refs/treebroom/` shows in `git log --all`, like a stash does. A pack that git does not collect would be invisible, and useless as soon as the base is rewritten.
- **Renaming instead of deleting** means that only the build directories free space at once. They are most of it, and `treebroom empty` frees the rest.

## Deviations

- **No Windows build.** The guarantees rest on renaming directories that may be open, and on seeing which programs use one. Both work differently there, and nothing was tested on it.
- **`list` exits 0 when something may go.** It makes a list and does not judge.

## Done

- Every form of hidden work in the prior art study keeps its worktree, tested with real git, and each check fails a test when it is taken out.
- A removed worktree comes back with the same files, times, index, logs, references and settings, also after `git gc --prune=now`, and after being killed between any two steps.
- The tests pass on git 2.31, 2.34, 2.39, 2.43, 2.47 and the newest one.
- The budgets are met.
- Every option, exit code and JSON field is documented and tested.
