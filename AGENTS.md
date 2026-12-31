# Contributing to Lumon

[Usage and prerequisites](README.md) · [Architecture decisions](docs/adr/)

## Development

- Give each parallel task its own branch and worktree under `.worktrees/`.
  Work and test there. Record the branch, worktree and affected areas in the
  ticket. Leave other people's changes and running programs intact.
- Build with `cargo xtask build` for `target/release` or `cargo xtask build --debug`
  for `target/debug`. Run programs only from these directories. The build replaces
  binaries only after compilation succeeds and keeps running instances alive.
  Direct Cargo builds bypass this protection. `target/build-cache` is internal.
- Run `cargo test --locked -p <package>` for each affected package.
  Before every push, `cargo xtask check` must pass. It checks formatting, runs
  Clippy and tests, and checks the service installer on Linux.
- Keep commits small and focused. Omit co-author trailers. Use synthetic data
  in examples and tests. Never commit personal details, email addresses,
  private paths or local measurement logs. Preserve third-party notices.

## Integration and packaging

- Run `git rebase main` in the task worktree and repeat the affected checks.
  If `main` changes, rebase again. In the main checkout, merge into `main`
  only with `git merge --ff-only <branch>`.
- After merging, run `cargo xtask build` in the main checkout to build the
  release. Remove a worktree only when it is clean and fully merged.
- The version is under `[workspace.package]` in [Cargo.toml](Cargo.toml).
  `cargo xtask dist` creates a directory and an archive in `target/dist`.
  It keeps local paths and names out of both and stops if a file still has one.
  Package for Linux from a clone in a Linux file system to keep the permissions.
  The Windows package requires the sensor helper.
- When dependencies change, fetch Cargo dependencies and restore NuGet packages.
  Review the [third-party notices](packaging/third-party/README.txt) and update
  them with `python packaging/collect-notices.py`. Before distributing Lumon,
  include its license and the notices for all bundled components.
