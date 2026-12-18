# Contributing

Thanks for helping with the MeshLLM tray. It is a small Windows app, so changes are reviewed quickly.

## Reporting a bug

Open an issue at https://github.com/Mesh-LLM/mesh-llm-tray/issues. Please include:

- the tray version (the release you downloaded, or the commit you built);
- the MeshLLM version (`mesh-llm --version`);
- your Windows version;
- what you did, what you expected and what happened instead.

Ideas and feature requests go in issues too.

## Reporting a vulnerability

Do not open a public issue. Follow [SECURITY.md](SECURITY.md), which uses GitHub's private vulnerability reporting.

## Proposing a change

1. Fork the repository and create a branch from `master`.
2. Make your change and open a pull request against `master`. Explain what it changes and how you tested it on Windows.
3. Every change goes through a pull request, and `master` only takes it once CI is green. The maintainer reviews outside contributions before merging them; pull requests are squash-merged.

Requirements for every pull request:

- code formatted with `cargo fmt`;
- `cargo clippy --all-targets -- -D warnings` passes with no warning;
- `cargo test` passes;
- the Windows CI (tests, release build, smoke test, CodeQL) is green.

## Tests

Major new functionality must come with automated tests in the same pull request. Put unit tests next to the code they cover (`#[cfg(test)]` modules in `src/`). Behaviour that only the running tray shows, such as the menu, should at least keep the CI smoke test passing.

Run them with:

```bash
cargo test
```

## Versions and releases

The project follows [Semantic Versioning](https://semver.org/). Each release is a git tag `vX.Y.Z` that matches the `version` in `Cargo.toml`, and the release workflow publishes the exe, its `.sha256` and a signed provenance attestation from that tag. When mesh-llm publishes a new release, a scheduled job bumps the patch version and opens a pull request; merging it to `master` tags and releases the tray. Any push to `master` that brings a version with no tag yet releases the same way.

Notable changes are recorded in [CHANGELOG.md](CHANGELOG.md). If your change matters to users, add a line under **Unreleased**.
