# Agent instructions

- Read the relevant files and inspect the working tree before editing. Preserve
  unrelated user changes.
- Make the smallest complete change that meets the request. Follow existing
  patterns and avoid speculative abstractions, dependencies, and features.
- Check affected callers, tests, configuration, and documentation; update links
  when moving files.
- Use `docs/` for current repository behavior. Keep implementation plans, planned
  tasks, and future design proposals under `.dev/`. Clearly distinguish planned
  capabilities from working features in the README and other documentation.
- Distinguish the Rust application's implemented commands from planned provider
  coverage. Do not describe planned commands or features as implemented.
- Leave `scratch/history.sqlite` unchanged; it is a reference database. Use a
  fresh database for application work.
- Keep credentials, tokens, and other secrets out of source, fixtures, and logs.
- Put generated test data and diagnostic run artifacts (databases, downloaded
  archives, scratch scripts, logs, and temporary fixture files) under the
  repository's ignored `runs/` directory. Keep small permanent source fixtures
  in `tests/fixtures/`; do not commit generated run artifacts.
- Run checks appropriate to the change. Add focused tests for nontrivial logic
  when code exists; documentation-only changes need link and diff checks.
- Report what changed, what was checked, and any remaining limitations. Do not
  claim checks passed unless they were run.
