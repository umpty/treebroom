<img src=".github/logo.svg" width="72" height="72" alt="">

# treebroom

Shows which git worktrees and branches are done, removes them without losing work, and can undo it.

Not released yet.

## Install and update

Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/umpty/install/main/install.sh | sh -s -- treebroom
```

Windows:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/umpty/install/main/install.ps1))) -Name treebroom
```

Run the same command again to update. With Homebrew: `brew install umpty/tap/treebroom` and `brew upgrade`.

## Usage

```sh
treebroom
```

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)
