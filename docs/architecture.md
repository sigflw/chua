# Application architecture

`src/cli.rs` parses `fetch` and `status`, validates shared options, opens the
database with its fixed timezone, acquires a per-database run lock, and
dispatches only to implemented routes. `src/adapters/` contains three
source-specific importers: ANA conventional CSV, ANA telemetry JSON, and INMET
automatic annual ZIP archives. They share `adapters::FetchResult`; there is no
provider trait or generic retrieval framework.

`src/db.rs` owns schema creation, provider-qualified station inventory,
canonical variable registration, temporary parser staging, value-version
upserts, preferred-value view, timezone normalization, coverage-gap selection,
and atomic value-plus-coverage commits. The database schema and its current
limits are described in the [SQLite documentation](database.md).

`src/ana_hidroweb.rs` provides the public ANA HidroWeb frontend client, runtime
token handling, bounded response reads, retries, and rate limiting. It does not
persist HTTP attempts or request history. Logs contain ordinary run and retry
diagnostics; no credentials or tokens are printed.

Fetch decisions use successful coverage rather than observation maxima. Each
route subtracts already covered half-open intervals, processes only the
remaining gaps, and commits a completed scope with its observations. A valid
no-data response can cover a scope. Failed or incomplete transfers, malformed
responses, and missing source members do not. `--refresh` retrieves the
requested interval again without deleting values omitted from the refreshed
response. Provider imports never overwrite `local_curated` values.

ANA conventional retrieval imports `rain`, `level`, and `flow` with daily
intervals. ANA telemetry uses the same codes with cadence and statistic set to
`as_published`. INMET automatic archives expose 17 measurement codes; hourly or
previous-hour intervals and statistics are stored on each station-variable
registration, not in the codes. Maximum and minimum measurements keep separate
codes. See [ANA limits](ana-status.md) and [INMET behavior](inmet-automatic.md).

The application has no schema migrations. Generated databases, downloads, and
diagnostics belong under ignored `runs/`; the reference at
`scratch/history.sqlite` is never modified. Other ANA/INMET providers and local
INMET conventional BDMEP imports are future work, not implemented commands.
