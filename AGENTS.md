# Agent instructions

## Commits

- Every applied feature or fix must be committed once it is done and verified. Do not leave finished work uncommitted.
- Use Conventional Commits: `type(scope): description`, in English, imperative, lowercase, no trailing period.
  - Types: `feat`, `fix`, `refactor`, `perf`, `docs`, `test`, `build`, `ci`, `chore`.
  - Scope is the affected area, e.g. `delivery`, `memory`, `pipeline`, `adapters`.
- One logical change per commit. Include its tests and doc updates in the same commit.
- Do not add `Co-Authored-By`, "Generated with Claude Code" or any other attribution line to commit messages.

## Versioning

- Menvane follows [Semantic Versioning](https://semver.org/). The version lives in `[workspace.package]` of the root `Cargo.toml`.
- Record every user-visible change under `## [Unreleased]` in `CHANGELOG.md`.
- To release: move the entries to a new `## [x.y.z] - date` section, bump the version, run `cargo check` to update `Cargo.lock`, commit as `chore(release): vX.Y.Z` and tag it `vX.Y.Z`.
