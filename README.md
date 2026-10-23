# Hydrological observations CLI

This Rust CLI imports public historical observations into a fresh SQLite
database from **INMET automatic annual archives** (2000 onward) and **ANA
HidroWeb conventional station CSV archives**. ANA currently parses seven
verified observation products: rainfall, climate, water level, discharge,
discharge summaries, sediment measurements, and water-quality samples. The
rating-curve and cross-section products remain outside observation-series
import. See the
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
coverage remain unverified. ANA telemetry and INMET conventional BDMEP exports
are not implemented.

See [INMET automatic archive behavior](docs/inmet-automatic.md) for its command,
variables, coverage semantics, and recovery limits. The reference database at
`scratch/history.sqlite` is not an application database and is never modified
by the CLI.

Build and check the application with `cargo build`, `cargo test`, and
`cargo clippy --all-targets -- -D warnings`.
