# Application architecture

The CLI in `src/cli.rs` owns argument parsing, explicit provider-route dispatch,
request lifecycle, and output. Each implemented route has one retrieval adapter
under `src/adapters/`: `ana_hidroweb_conventional.rs` owns conventional ANA
retrieval and CSV parsing, `ana_hidroweb_telemetry.rs` owns ANA telemetry JSON
retrieval and parsing, and `inmet_automatic_archives.rs` owns INMET annual
archive retrieval, parsing, and source-specific request resolution. They return
the shared `adapters::FetchResult`; the CLI adds request ID and mode before
persisting the result.

`src/ana_hidroweb.rs` holds the public HidroWeb frontend client, runtime
request-token handling, bounded GET and retry behavior, and rate limiter. The
conventional and telemetry adapters share this public frontend support; each
keeps its source-specific parsing and coverage rules. `src/db.rs` owns shared
request, manifest, coverage, and observation persistence. There is no provider
trait or generic retrieval framework.

The [SQLite schema](database.md) follows the reference's core observation
entities while retaining source dimensions and request provenance. Schema
changes use fresh prototype databases, without migrations or compatibility code.

ANA telemetry uses the public station catalog and generation route, which
returns measurement JSON inline. The importer stores the source offset and
quality-control fields, filters UTC date ranges, and commits each station/window
with its observations and checkpoint. Nationwide coverage and source variants
outside the verified samples remain unverified. Separate ANA HidroWebService
and INMET API adapters, plus local INMET conventional BDMEP imports, remain
planned. See the [README](../README.md) and [ANA status](ana-status.md) for
current support and limits.
