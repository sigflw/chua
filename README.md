# Hydrological observations CLI

This Rust CLI imports public historical observations into a fresh SQLite
database from **INMET automatic annual archives** (2000 onward), **ANA HidroWeb
conventional station CSV archives**, and **ANA telemetry JSON**. ANA currently
parses seven verified conventional observation products and the telemetry
rainfall, water-level, and discharge fields. Rating curves and cross-sections
remain outside observation-series import. See the
[ANA source and coverage status](docs/ana-status.md) for exact limits.

Example ANA retrieval:

```sh
cargo run -- fetch --provider ana --station-type conventional \
  --stations 74100000 --mode historical \
  --start 1965-01-01 --end 2026-05-31 --variables all \
  --db observations.sqlite
```

`--stations all` reads the public paginated conventional-station catalog and
downloads individual station archives serially. It is available but has not
been run nationwide. `--variables all` covers the seven parsed observation
products found in the verified samples; source-format changes and wider station
coverage remain unverified.

Example ANA telemetry retrieval:

```sh
cargo run -- fetch --provider ana --station-type telemetry \
  --stations 65310001 --mode historical \
  --start 2026-10-20 --end 2026-10-20 \
  --variables all --db observations.sqlite
```

Telemetry searches the catalog by each requested public station code; only
`--stations all` loads the complete catalog. It retains source
timestamps and quality-control fields, and filters padded requests to the exact
UTC dates selected. `--request-window-days` defaults to `3650` (`10 * 365`)
and limits the remote elapsed interval, including one day of padding at each
end. Assigned UTC windows therefore span at most 3648 days by default, with
the final window clipped to the requested range. The minimum setting is three
days; the option applies only to ANA telemetry.
Cadence and statistic remain `as_published` because the payload does not
establish them. `--start latest` rereads the latest stored boundary date; older
revisions require an explicit historical refresh. Nationwide telemetry coverage
and other source variants remain unverified. INMET conventional BDMEP imports
and separate ANA/INMET API adapters remain planned. See
[application architecture](docs/architecture.md).

See [INMET automatic archive behavior](docs/inmet-automatic.md) for its command,
variables, coverage semantics, and recovery limits. The reference database at
`scratch/history.sqlite` is not an application database and is never modified
by the CLI.

The prototype uses a fresh application schema aligned with the reference's
core observation tables, with source detail and request provenance retained.
Use a fresh database after schema changes; no migration or compatibility layer
is provided. See [SQLite schema](docs/database.md).

Build and check the application with `cargo build`, `cargo test`, and
`cargo clippy --all-targets -- -D warnings`.
