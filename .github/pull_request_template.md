## What

Brief description of the change.

## Why

Link to the issue this addresses: Fixes #___

## How

Summary of the approach taken.

## PR Checklist

### Quality Gates (all required)

Without devenv, run the `cargo` command in parentheses.

- [ ] `devenv shell ws-fmt` (`cargo fmt --all`) — code is formatted (Edition 2024)
- [ ] `devenv shell ws-clippy` (`cargo clippy --workspace --all-targets -- -D warnings`) — zero warnings
- [ ] `devenv shell ws-test` (`cargo nextest run --workspace`) — all non-ignored tests pass
- [ ] `devenv shell ws-check` (`cargo check --workspace`) — fast workspace compilation check

### Code Quality

- [ ] New code has tests (unit, integration, or property tests as appropriate)
- [ ] Public APIs have rustdoc comments with `# Example` sections
- [ ] No `println!`/`eprintln!` in library code (use `tracing` instead)
- [ ] No hardcoded secrets, API keys, or local paths

### Hygiene

- [ ] No local development artifacts (`.env`, `.DS_Store`, IDE configs, build dirs)
- [ ] No unrelated changes mixed in (formatting, refactoring, other features)
- [ ] Branch naming follows convention (`feat/`, `fix/`, `docs/`, etc.)
- [ ] Commit messages follow conventional format (`feat:`, `fix:`, `docs:`, etc.)
- [ ] PR targets `main` branch

### Documentation (if applicable)

- [ ] Changelog fragment added under `changelog.d/` for user-facing changes (see `changelog.d/README.md`)
- [ ] README updated if crate capabilities changed
- [ ] `docs/design/roadmap-4.0.md` row updated if this starts, finishes or changes a tracked item
- [ ] Examples added or updated for new features
