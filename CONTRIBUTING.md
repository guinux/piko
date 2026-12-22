# Contributing to piko

## Building and testing

```bash
cargo build --workspace
cargo test --workspace
```

The tests use fixtures. The `#[ignore]`d tests read the real system (`/var/lib/pacman`,
`/etc/pacman.conf`), and only make sense on an Arch installation:

```bash
cargo test --workspace -- --ignored
```

## Before opening a pull request

These must pass:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
```

## Translating

Every text of piko is in `locales/`, with one directory for each language. `locales/README.md`
explains the files, the checks, and how to add a language.
