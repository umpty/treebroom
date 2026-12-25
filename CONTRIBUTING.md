# Contributing

This project follows the [umpty handbook](https://github.com/umpty/handbook). Read `process.md` there before the first change.

```sh
make check
```

runs the lint, tests and audit of CI. `make fmt` formats. A change is ready when `make check` passes.

## Requirements

- Rust through [rustup](https://rustup.rs); the toolchain is pinned in `rust-toolchain.toml`
- make
- `make setup` installs the remaining tools

## Deviations

- There is no Windows build. The safety of this tool rests on renaming directories and on seeing which programs use them, and both work differently there.
- `make check` tests with the git on your machine. The workflow `git-versions` runs the same tests with the oldest supported git and several others.
