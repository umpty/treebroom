<img src=".github/logo.svg" width="72" height="72" alt="">

# treebroom

Shows which git worktrees and branches are done, removes them without losing work, and can undo it.

Not released yet.

## Install and update

```sh
curl -fsSL https://raw.githubusercontent.com/umpty/install/main/install.sh | sh -s -- treebroom
```

Run the same command again to update. With Homebrew: `brew install umpty/tap/treebroom` and `brew upgrade`. It runs on Linux and macOS and needs git 2.31 or newer.

## Usage

```sh
cd ~/code
treebroom list
```

```
shop  4 worktrees, 6 branches, fetched 2 hours ago
  done       shop-login [login]    1.2 GiB  all of it is in origin/main since 3f2a9c1d0
  keep       shop-cart [cart]      640 MiB  2 commits not merged and only here
  keep       shop-pay [pay]         18 MiB  1 file ignored by git and only here: .env
                                            all of it is in origin/main since 77b01ce42
  forgotten  shop-search [search]  210 MiB  5 commits not merged, on a remote branch, unused for 94 days
  done       branch fix-typo                merged into main
```

It searches the directory for repositories and judges every worktree and branch in them. Nothing is changed. To see what would go, and then remove it:

```sh
treebroom clean --dry-run
treebroom clean
```

`clean` shows the plan and asks. In a script, `--yes` answers. And if it was a mistake:

```sh
treebroom undo
```

Every command also takes the directories to search. More examples:

```sh
treebroom clean --forgotten --idle 90 ~/code
treebroom clean --disposable '*.log' --disposable dist ~/code
treebroom list --json ~/code
treebroom empty --older-than 7 ~/code
```

`treebroom help <command>` describes every option and the JSON output. `treebroom completions <shell>` prints a completion script and `treebroom man` the manual page.

### What keeps a worktree

- Changed, staged and untracked files.
- Files that git ignores, unless the first worktree has the same or a build makes them again.
- Changes to files marked `assume-unchanged` or `skip-worktree`.
- Commits on a detached head, also those that it left behind.
- A stash that was made in it. A rebase, merge, cherry-pick, revert or bisect in progress.
- Another repository inside it, however deep. Commits, stashes and files in its submodules.
- Large files of Git LFS that the repository does not hold.
- A lock, something mounted in it, directories of another user, write protection, or a running program that works in it.
- Anything that cannot be examined.

### What counts as merged

A branch is merged when a base branch contains its commit. For a squash or a rebase one commit of the base has to exist in which every file that the branch changed is the same, or has the change without a remainder. When a commit changed the same files and the content differs, the branch is `unsure` and stays. Names, messages and pull requests prove nothing.

The base branches are the default branch of `origin` and `upstream`, and `main`, `master`, `trunk`, `develop`, `development` and `dev`, there and in the repository itself. `--base` names another. These branches, `staging`, `production`, `gh-pages`, `release` and `release/*` are never removed, and `--keep` adds to them. treebroom does not fetch, so run `git fetch` first.

### Undo

A removed worktree is moved into `.git/treebroom` of its repository, with its index and logs, and `refs/treebroom` keeps its commits. `undo` puts everything back. `clean` deletes for good what has been there for 30 days, or for the days in `--undo-days`, and `treebroom empty` does it at once.

Directories that a build makes again, such as `node_modules` and `target`, are deleted right away and do not come back. The plan names them. They are only recognized next to their project file or by a [cache tag](https://bford.info/cachedir/).

### What to know

- A program that uses a worktree is seen when it belongs to you and runs on the same system. One of another user or in a container may not be.
- After a squash the versions between the first and the last commit exist only in the undo copy.
- `git log --all` shows the commits that are kept for undo.

### Speed

`list` on 200 worktrees of 1000 files in 10 repositories took 0.8 seconds, the median of ten runs on a Linux worker of GitHub with four processors. On an Apple M4 Max that was busy with other work it took between 3 and 6 seconds, because macOS starts programs more slowly. Large build directories take longer, because every file in them is measured. `--no-size` skips that.

## Configuration

`git config` holds what should always apply, for one repository or with `--global` for all:

```sh
git config --global --add treebroom.disposable '*.log'
git config --add treebroom.base next
git config --add treebroom.keep 'demo/*'
```

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)
