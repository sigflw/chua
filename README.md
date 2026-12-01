# CHUA — Climate & Hydrology Unified Access

CHUA aims to provide easy access to multiple sources of climate and hydrology
data, together with analytical tools. The current implementation focuses on
data retrieval and storage; analytical tools and broader provider coverage are
planned.

This Rust CLI stores public observations in a fresh SQLite database. The
implemented routes are ANA conventional HidroWeb CSV, ANA telemetry JSON, and
INMET automatic annual archives. ANA conventional imports currently support
only daily rainfall, water level, and discharge fields from `Chuvas.csv`,
`Cotas.csv`, and `Vazoes.csv`. Recognized summary, climate, sediment, water
quality, rating-curve, and cross-section files are skipped with a warning.
See [ANA support and limits](docs/ana-status.md).

```sh
cargo run -- fetch --provider ana --station-type conventional \
  --stations 74100000 --mode historical \
  --start 1965-01-01 --end 2026-05-31 --variables all \
  --db observations.sqlite

cargo run -- fetch --provider ana --station-type telemetry \
  --stations 65310001 --mode historical \
  --start 2026-10-20 --end 2026-10-20 --variables all \
  --db observations.sqlite

cargo run -- fetch --provider inmet --station-type automatic \
  --stations A001 --mode historical \
  --start 2025-01-01 --end 2025-01-02 --variables rain \
  --db observations.sqlite

cargo run -- status --db observations.sqlite
```

All routes accept comma-separated station and variable selections or `all`.
Dates are inclusive; `--end now` resolves once to the current date in the
database timezone. `--start latest` resumes from the end of successful
station-variable coverage and does not reread covered dates. Use `--refresh` to
retrieve the requested period again. Unsupported variables fail explicitly.
ANA conventional and telemetry share `rain`, `level`, and `flow`; INMET
precipitation also uses `rain`. Cadence and statistic belong to each
station-variable registration. Other INMET codes identify measurements, with
maximum and minimum measurements kept distinct.

New databases use the fixed `-03:00` offset. Choose another fixed offset with
`--timezone +02:00` when creating a database. A later explicit mismatch is
rejected because existing timestamps and coverage would need conversion.
Known-offset source timestamps are converted to the database offset; unknown
wall times use it directly. Date-only observations stay dates.

Successful coverage, including successful no-data responses, suppresses repeat
downloads for the covered scope. Failed or incomplete retrievals do not advance
coverage. `status` reports station inventory, registered station-variable
pairs, preferred observations, stored versions, checked coverage, and timezone.

Downloads and generated diagnostic files belong under the ignored `runs/`
directory. The reference database at `scratch/history.sqlite` is read-only for
this application. The application has no migrations or legacy variable aliases;
use a fresh database and re-import after variable-code changes. See
[SQLite schema](docs/database.md),
[architecture](docs/architecture.md), and [INMET archive behavior](docs/inmet-automatic.md).

Planned provider routes are tracked under `.dev/`; they are not implemented
unless listed above. Build and check with `cargo build`, `cargo test`, and
`cargo clippy --all-targets -- -D warnings`.
