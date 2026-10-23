# Milestones 1 and 2: INMET automatic archives

Implementation status: the assigned INMET automatic annual-archive behavior is
implemented and accepted by parent review after one correction round. This does not complete ANA
retrieval, INMET conventional imports, authenticated APIs, or a nationwide
historical run. Current usage is in [`docs/inmet-automatic.md`](../docs/inmet-automatic.md).

## Implemented behavior

- Added a Rust CLI with `fetch` and `status`. It validates provider, station
  type, mode, dates, station codes, and canonical variable names before import.
  `--start latest` resolves every selected station/variable independently,
  requires successful state for each, rereads the boundary date inclusively,
  and rejects a resolved boundary after the requested end. `--end now` resolves
  once to the UTC date. Incremental requests warn only when their interval is
  longer than 60 elapsed days.
- Added schema version 1 for providers, automatic stations, canonical
  variables, product-specific series, requests, HTTP attempts, annual manifests,
  actual publication coverage, observations, and per-series sync state. Revised
  observations upsert by station/product/variable/time identity. Observation
  updates, publication coverage, checkpoints, and manifest completion commit
  together. `scratch/history.sqlite` is guarded against mutation.
- Added public HTTP retrieval for INMET annual ZIP files from 2000 onward. It
  records actual request URLs, status, range start, response bytes, validators,
  errors, and artifact SHA-256. Transfers are serial, start at least one second
  apart, and retry transient failures at most three times after the first
  attempt while honoring `Retry-After`. Range resumption requires a strong ETag
  or Last-Modified value. Full responses restart the file; 206 ranges and
  validators are checked; 416 succeeds only for a complete valid ZIP with
  unchanged validators.
- Added streaming ZIP/CSV parsing without extraction. Parser staging uses
  temporary SQLite batches of 1,000 rows. Actual decompressed bytes are capped
  at 1 GiB per ZIP entry and 8 GiB per parsed archive; CSV records are capped at
  64 KiB before allocation. Only successful imports delete their downloaded
  archive. Incomplete archive files can resume or be re-imported after process
  interruption.
- Added mappings for all 17 verified observation fields. Unknown nonempty
  headers, duplicate mappings, nonempty fields beyond the header, nonempty data
  under a blank header, missing metrics, and non-UTC hour headers fail
  explicitly. Legacy and modern verified date/hour formats are parsed. Numeric
  decimal commas and valid zeros are preserved; blank and `-9999` become SQL
  `NULL`, with source text retained. Pressure values keep literal source units
  (`mB` or `hPa`) while the variable catalog uses canonical `hPa`.
- Added per-series publication and checkpoint handling. Warnings distinguish
  missing source observations in the requested interval from archive coverage
  ending before the requested end. Neither condition advances checkpoints past
  verified data. Archives with no supported station CSV fail. A partial
  multi-year retrieval is recorded and returns a nonzero error.
- Added a canonical-database sibling file lock for writable runs. It serializes
  concurrent CLI requests using the same database, including symlink aliases.
  After acquiring the lock, the next run marks old resolving/running requests,
  incomplete attempts, and unfinished manifests interrupted or failed. This
  relies on one process holding the lock for each writable run.

Transfers remain deliberately serial (maximum concurrency one), avoiding a
worker queue while source behavior is being verified. This has no parallel
download throughput and makes no claim about an INMET quota.

## Checks and source evidence

- `cargo fmt --all -- --check` — passed.
- `cargo clippy --all-targets -- -D warnings` — passed.
- `cargo test` — passed, 26 tests. The local HTTP mock server exercises
  interrupted-body resume with `206` and `If-Range`, ignored ranges returning
  `200`, changed validators on `206` and `416`, complete/incomplete `416`, weak
  ETag rejection, retry timing and `Retry-After`, the four-attempt ceiling,
  corrupt/truncated ZIP failure state, and request-start spacing. Other tests
  cover bounded records and decompression (including one-byte reads splitting
  escaped quotes), empty-source archives, per-stream latest state, publication
  lag without checkpoint advancement, UTC/header/units, and abandoned-run
  reconciliation with symlink lock aliases.
- `git diff --check` — passed.
- Live smoke on 2026-10-22: fetched the public 2000 archive and imported A001
  into a fresh database at `/tmp/inmet-round1-final-smoke.sqlite`. HTTP status was
  200; archive size was 526,731 bytes and SHA-256 was
  `c6c600e3a742a539e401f1522aef40fdc2bb0c772818dda5c706052bcc2039af`. The run
  parsed 5,736 rows across 17 variables and inserted 97,512 values. Source
  timestamps ranged from `2000-05-07T00:00:00Z` to `2000-12-31T23:00:00Z`;
  11,664 values were missing and 5,080 were zero. The database contains 17
  checkpoints and passes SQLite integrity and foreign-key checks.
- Repeated the same live request. It inserted 0 and updated 97,512 existing
  identities; the database still contains exactly 97,512 observations. The
  repeated archive checksum matched. Both requests and manifests completed.
  Earlier independent parent review compared all stored values for this sample
  against the source and found all 97,512 matched.
- `scratch/history.sqlite` still has SHA-256
  `920d3ffce9a6e926b47321f7408f319224f35cf031b13eae5ffaf0c47852c699`.
- The checked-in 1,030-byte 2025 A001 fixture is an excerpt used to exercise
  modern date/hour fields and all 17 mappings. It is not a live 2025 import.

## Limits and remaining verification

- No nationwide historical run was attempted. Only the 2000 A001 annual archive
  was imported live. The 2025 format was parser-tested from a fixture, and older
  unverified header/encoding variants may fail explicitly until mapped.
- `--stations all --start latest` was not live-tested. It derives active codes
  from the current-year archive plus locally known stations; a retired station
  absent from both cannot be discovered. A current-year archive may lag the
  requested end because the workflow uses annual historical files.
- No authenticated fallback, recent-data route, ANA retrieval, INMET
  conventional/BDMEP, or other provider is implemented. No credentials or
  nationwide fetch were used.
