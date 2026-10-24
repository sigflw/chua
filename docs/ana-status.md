# ANA HidroWeb retrieval status

The CLI implements ANA conventional CSV and telemetry JSON routes through the
public HidroWeb frontend. It does not use personal credentials, authenticated
HidroWebService or SOAP routes, browser automation, or CAPTCHA workarounds. The
frontend is undocumented and may change; compatibility beyond the described
formats and fixtures is unverified.

## Conventional stations

```sh
cargo run -- fetch --provider ana --station-type conventional \
  --stations 74100000 --mode historical \
  --start 1965-01-01 --end 2026-05-31 --variables all \
  --db observations.sqlite
```

The supported variables are `rain`, `level`, and `flow`.
`--variables all` selects those three. Their station-variable registrations
use a daily interval. Values are read from
`Chuvas.csv`, `Cotas.csv`, and `Vazoes.csv`. The importer recognizes
`Clima.csv`, `ResumoDescarga.csv`, `Sedimentos.csv`, `QualAgua.csv`,
`CurvaDescarga.csv`, and `PerfilTransversal.csv`, skips them with a warning,
and fails if no supported core CSV is present. Monthly summaries, climate,
event, rating-curve, and cross-section observations are not imported. An
explicit unsupported variable fails before retrieval.

ANA consistency code `1` is stored as `provider_raw`; code `2` is stored as
`provider_curated`. Unknown or missing codes fail. Blank daily measurements
remain `NULL`; valid zeroes remain zero. Provider updates never replace
`local_curated` values.

Level and discharge daily records carry a source measurement type or method,
`MediaDiaria`, source hour, and time basis. These source definitions are
registered with the canonical station-variable pair; incompatible meanings
fail instead of allowing processing order to choose. Rainfall source types are
also distinguished. Registration happens only for rows in the requested
uncovered scope, so an out-of-scope historical definition in a multi-year CSV
does not block a newer query. Source wall times without a timezone use the
database offset; date-only values remain dates.

Selected stations download their individual archive. `--stations all` reads
the paginated public catalog and downloads station archives serially; a
nationwide run has not been performed. Successful archive responses cover the
requested gaps, including no-data gaps. Values and coverage commit together.
Failed downloads, malformed CSV, and archives without a supported product do
not cover the affected periods. `--start latest` resumes at the latest
successful coverage end. A fully covered range is a no-op; `--refresh` rereads
the selected range without deleting observations omitted by the new archive.

## Telemetry stations

```sh
cargo run -- fetch --provider ana --station-type telemetry \
  --stations 65310001 --mode historical \
  --start 2026-10-20 --end 2026-10-20 --variables all \
  --db observations.sqlite
```

The public catalog maps each numeric public station code to ANA's separate
internal ID. A selected station queries the catalog by its public code;
`--stations all` reads the complete catalog. The importer requests
`documento/gerarTelemetricas` and accepts inline `medicoes` JSON. It does not
download the optional ZIP. It validates station identity and required quality
fields but stores only measurements and timestamps.

Telemetry variables are `rain` (mm), `level` (cm), and `flow` (m3/s). Their
interval and statistic are `as_published`, because the response does not
establish cadence or whether values are readings or aggregates. Values use
`provider_raw`; numeric zero and explicit null are preserved. Known source
offsets are converted to the database offset. Quality flags are not retained as
an observation dimension.

Telemetry windows use dates in the database timezone, convert midnight
boundaries to UTC for the API, and pad remote requests by one calendar day at
both ends. Returned values are filtered to each assigned gap window and
selected variable. `--request-window-days` limits the remote elapsed interval
including padding; it defaults to 3650 days and cannot be less than three. An
empty successful `medicoes` array still covers its requested gap. Failed
requests, malformed JSON, and missing station data do not advance coverage.

`--start latest` resumes each station-variable from its latest covered local
boundary. It does not automatically reread older dates for source revisions;
use `--refresh` to do so. Incremental ranges longer than 60 days warn and
continue. Historical completeness, nationwide availability, and variants
outside the retained fixtures have not been established.

## Shared behavior and follow-up

All route end dates are inclusive; `--end now` resolves once in the database
timezone. New databases default to fixed `-03:00`; use `--timezone ±HH:MM` when
creating a database. Changing an existing database's timezone is rejected
because stored observations and coverage need conversion. See
[database behavior](database.md).

Additional ANA HidroWebService/SOAP routes, rating curves, cross-sections, and
source products are not implemented. INMET conventional BDMEP and other
provider routes are future work, not current CLI commands.
