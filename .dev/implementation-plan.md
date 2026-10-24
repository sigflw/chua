# Implementation plan

The [observed-data contract](observed-data-contract.md), agreed on 2026-10-24,
is implemented and supersedes this plan's observation-model and persistent
bookkeeping choices. This file preserves the original plan and source
investigation; its proposals are not a current feature list. See the
[README](../README.md), [architecture](../docs/architecture.md),
[ANA status](../docs/ana-status.md), and
[INMET archive guide](../docs/inmet-automatic.md) for current behavior.

Scope agreed on 2026-10-22; implementation state updated on 2026-10-23.
INMET automatic annual archives, ANA conventional retrieval, and ANA telemetry
JSON retrieval/import are implemented; see [the README](../README.md),
[architecture](../docs/architecture.md), and [provider status](../docs/ana-status.md)
for current behavior and verified limits. Earlier milestone evidence notes were
removed and are not recreated here.

This implementation uses ANA's public HidroWeb frontend routes and its
short-lived runtime-generated request token. It does not use personal
credentials or CAPTCHA tokens. Separate ANA HidroWebService and INMET API
adapters are scoped follow-up work, not implemented by this change; no personal
API credentials are authorized here.

## Agreed behavior

- Cover ANA conventional and telemetry stations and INMET automatic and
  conventional stations. Prefer public bulk historical exports and direct HTTP.
- Support nationwide retrieval across all available years, with station and
  date filters. Implement coverage in stages, without dropping any station type
  from the plan.
- Expose all observation variables available in supported exports through a
  variable-selection parameter, including `all`. Do not add rating curves,
  cross-sections, forecasts, or derived hydrological models.
- Require an explicit `historical` or `incremental` mode, start, and end.
  Start accepts a date or `latest`; end accepts a date or `now`.
- Resolve `latest` separately for each station/series from successful local
  synchronization state. Re-read its boundary date. If state is absent, require
  an explicit start date rather than silently choosing a historical period.
- Resolve `now` once per run. Convert dates to provider request boundaries using
  the source's documented time basis. Do not assume all providers use UTC.
- Warn and continue when a resolved incremental interval exceeds 60 elapsed
  days. Exactly 60 days does not warn. Report the affected scope for requests
  whose `latest` dates differ. Long historical requests do not produce this warning.
- Update revised observations on re-import. Preserve distinct source products,
  consistency levels, and temporal meanings; do not merge those as revisions.
- Register logical retrieval/import requests and individual HTTP attempts in
  SQLite, including failures and retries.
- Keep logs and a manifest, but do not retain downloaded source archives or
  complete source rows permanently. Temporary partial downloads may remain
  until resumed; remove completed source files after successful import.
- For the implemented ANA workflows, use public HidroWeb frontend HTTP routes,
  including its runtime-generated short-lived public request token. Personal
  credentials, separate authenticated HidroWebService adapters, browser
  automation, and CAPTCHA workarounds are outside this implementation.
- Initially accept manually requested INMET conventional BDMEP exports. Do not
  automate email or introduce browser automation.
- Use a fresh SQLite database. Leave `scratch/history.sqlite` unchanged.

## Source investigation

“Verified” below refers to direct inspection or an HTTP probe during this session,
not a complete compatibility or coverage test. No personal API credentials were
used and no BDMEP export request was submitted.

### ANA conventional: public HidroWeb ZIP exports

The [HidroWeb historical-series page](https://www.snirh.gov.br/hidroweb/serieshistoricas)
provides public station exports. The implemented public routes are:

```text
GET /rest/api/dadosHistoricos?page={page}&size={size}
GET /rest/api/dadosHistoricos?id={station}&page={page}&size={size}
GET /rest/api/documento/download/files?codigoestacao={station}&tipodocumento=csv&forcenewfiles=N
```

The catalog returned HTTP 200 with 40,807 entries during verification. A live
size-100 first page returned 100 items and reported 409 total pages; the full
live catalog was not fetched. A station filter returned one entry. The
implementation validates page numbers, totals, page size, last flags, unique
IDs, and completion before selecting `--stations all`; an offline two-page mock
verifies traversal. Catalog
metadata includes station name, municipality, state name, latitude, longitude,
and altitude. The code stores the verified name, municipality, state
abbreviation, and numeric coordinates/elevation when supplied. No nationwide
import was run.

Token-free metadata and archive requests returned HTTP 401. The current public
frontend's short-lived request-token flow returned HTTP 200 for the catalog and
for the direct single-station archive route. The runtime implementation reads
current signing configuration from the served frontend and keeps the generated
token in memory. It uses the verified `Authorization`, `Content-Type`, and
`HidroWeb-Front` headers, disables redirects, and never stores signing material
or tokens in the repository, fixtures, manifests, or logs. This undocumented
portal mechanism is not a personal authenticated-service API.

For station `737039`, a direct CSV ZIP download measured 28,907 bytes and
contained `737039_Chuvas.csv` and `737039_Clima.csv`. These files have a
semicolon-delimited header after a metadata preamble, decimal-comma numbers,
monthly rows, and provider status/consistency fields. Rainfall expands to daily
millimetres plus monthly total, maximum daily rainfall, rainy-day count, and the
reported annual total. The annual total is defined in mm by the ANA dictionary
(p. 35) and retains its aggregation year and source reporting month. Climate
expands to daily values and monthly max/min/mean/total/rain-day count, with
parameter and source hour as distinct series dimensions. Blank annual totals
remain null; numeric zero and source status are preserved.

For station `74100000`, a 230,276-byte archive contained `Cotas.csv` (2,585
monthly rows), `Vazoes.csv` (752 rows), and five other files. Live parsing
verified level and discharge products, consistency 1 and 2, level measurement
types 1 and 3, daily modes, source-hour variants, and monthly/daily fields.
The [ANA export manual](https://www.ana.gov.br/arquivos/infohidrologicas/cadastro/OrientacoesParaEnvioDosDadosHidrologicosColetadosDuranteaResolucaoANEEL_396_1998.pdf),
pp. 25–27 and 29–31, specifies level in cm, discharge in m3/s, the daily/monthly
fields, methods, source time, and annual mean. Annual values are retained with
the source reporting month and aggregation year; conflicting annual reports
within a year are not collapsed. Hourless series remain date-only and source
hours remain local wall times without a fabricated UTC offset. Ten nonempty
level daily cells fell outside their calendar month and were counted as rejected
with a warning.

The implementation parses seven observation CSV products:
`Chuvas.csv`, `Clima.csv`, `Cotas.csv`, `Vazoes.csv`, `ResumoDescarga.csv`,
`Sedimentos.csv`, and `QualAgua.csv`. The 74100000 archive also contains
`CurvaDescarga.csv` and `PerfilTransversal.csv`, which remain excluded from
observation-series import by the agreed scope. Unknown files and archives with
no supported observation product fail rather than produce a successful import.
The verified limits are summarized in [`docs/ana-status.md`](../docs/ana-status.md).

The event products preserve measurement identity with
`source_record_key`, allowing multiple measurements at one series timestamp
while repeat imports update the matching source record. Sedimentos uses the
linked liquid-discharge timestamp for `Cota`, `Vazao`, `AreaMolhada`,
`Largura`, and `VelMedia`; other fields retain sample time. QualAgua retains
the 147-slot status vector and marks dictionary units that remain unverified
instead of guessing. The official dictionary and field-specific details are
summarized in [`docs/ana-status.md`](../docs/ana-status.md).
QualAgua's identity key canonicalizes finite numeric depth while preserving
the source spelling in observation metadata. Application schema changes require
a fresh database and re-import; no migration or compatibility layer is retained.

The selected-file route is a separate frontend batch action limited to ten
stations and gated by an invisible reCAPTCHA callback. Its one-station probe
returned HTTP 504; it is not used by the CLI. The CLI paginates the verified
catalog and requests each station's direct single-file route serially. The
single-file route had early 25- and 30-second timeouts before a later successful
bounded request; don't generalize the selected-route challenge to this route.
No nationwide live run was requested or performed.

A public live import of 74100000 produced 112,931 normalized source cells. An
independent source-to-SQLite comparison matched all numeric/null values, raw
values, flags, and time bases with zero missing, extra, or mismatched identities.
A `--start latest` refresh inserted zero rows and updated 45 boundary values.
The sample and diagnostic artifacts remain under the ignored `runs/` directory.

### ANA telemetry: generated public HidroWeb archives

The public frontend generation and download actions use these routes:

```text
GET /rest/api/estacaotelemetrica
GET /rest/api/estacaotelemetrica?id={publicStationCode}&page={page}&size={size}
GET /rest/api/documento/gerarTelemetricas?codigosEstacoes={internalIDs}&tipoArquivo={format}&periodoInicial={timestamp}&periodoFinal={timestamp}
GET /rest/api/documento/baixarTelemetricas?codigosEstacoes={internalIDs}
```

The catalog's internal `id` differs from public `codigoEstacao`. The generation
route accepts internal IDs and, in verified samples, returned station objects
with `medicoes` JSON directly; samples required no asynchronous completion poll.
A ZIP download also succeeded. For stations `65310001` and `65260001` (internal
IDs `261451040` and `263550450`), the 2026-07-23 through 2026-10-21 JSON/ZIP
comparison matched 12,945 values across 4,315 timestamps, including four nulls.
JSON retains quality-control fields and source offsets; CSV drops quality-control
fields and represents times in UTC-03. The calls used the same public runtime
headers as conventional HidroWeb, without personal credentials or CAPTCHA
tokens.

The implemented importer consumes the JSON response directly, retains the
source timestamp and quality-control values, and does not impute missing values
or infer cadence. Interval and statistic remain `as_published`. It maps
`codigoEstacao` through a station-filtered catalog query to its internal `id`;
only `--stations all` loads the entire catalog. It requests one station at a
time with `--request-window-days` defaulting to 3650 remote elapsed days,
including one calendar day of padding on each bound, and commits observations and
successful checkpoints per window. The catalog's `ultimaAtualizacao` is
station metadata, not a measurement cursor; refreshes of older revisions require
an explicit historical range. The supported
variables are `ana_telemetry_rainfall` (mm), `ana_telemetry_level` (cm), and
`ana_telemetry_discharge` (m3/s). Station-wide coverage and other source
variants remain unverified. Diagnostic artifacts are under ignored
`runs/telemetry-diagnosis/`.

### Separate API adapters (scoped follow-up; not implemented here)

The [HidroWebService Swagger](https://www.ana.gov.br/hidrowebservice/swagger-ui/index.html)
documents separate API routes and window limits. The ANA HidroWebService and
INMET APIs are scoped for future adapters, but are not used by the implemented
public HidroWeb or INMET archive workflows. This implementation does not use
personal credentials. The legacy service notice advertises retirement; it is
not used as the foundation.

### INMET automatic: annual nationwide ZIPs

The [official historical-download index](https://portal.inmet.gov.br/dadoshistoricos/)
lists annual automatic-station archives from 2000 onward:

```text
https://portal.inmet.gov.br/uploads/dadoshistoricos/{year}.zip
```

- Verified a complete 526,731-byte download of the 2000 archive and inspected its
  station CSVs, including Brasília `A001`.
- Verified HTTP 206 byte-range responses, ETag, Last-Modified, and Accept-Ranges
  on the 2000 and 2024 archives. The 2024 archive reported 102,772,199 bytes.
- Fetch each year once for all selected stations, rather than downloading the
  same archive per station. Filter entries during import.
- The sample contains station metadata, hourly observations, UTC timestamps,
  semicolon delimiters, decimal commas, and `-9999` missing markers. Older and
  newer headers, encodings, and missing-value conventions need fixtures.
- Treat current-year archives as mutable and potentially incomplete. Record the
  provider's publication coverage independently of the requested end date.
  Never mark an entire year or a request through `now` synchronized just because
  the downloaded archive imported successfully.

### INMET conventional: BDMEP export and local import

The [BDMEP instructions](https://bdmep.inmet.gov.br/) describe multi-station,
variable/date-selected CSV exports, email confirmation, queued processing, and
download links expiring after 48 hours. They ask users to wait for completion
before submitting another request.

The [deployed frontend](https://bdmep.inmet.gov.br/static/js/main.2c26265e.chunk.js)
submits requests to `https://apibdmep.inmet.gov.br/requisicao`. This does not remove
the email-confirmation requirement. Initially the user requests/downloads the
export, and the CLI imports the file with its request scope supplied explicitly
or extracted from validated export metadata. Do not invent source URLs or claim
the tool performed the upstream request.

Obtain a representative conventional export before implementing its parser;
available resolution, quality fields, metadata, and time semantics are not yet
verified from an actual file. BDMEP should remain a distinct product from the
automatic annual archives.

### INMET Tempo and BNDMET: follow-up options

- [Tempo's station table](https://tempo.inmet.gov.br/TabelaEstacoes/A927) advertises
  intervals up to six months. Its [current frontend](https://tempo.inmet.gov.br/static/js/main.15ddd492.chunk.js)
  submits observation requests with reCAPTCHA to `/estacao/front/` and
  `/estacao/diaria/front/` at `apitempo.inmet.gov.br`. This is not the initial bulk
  route. Conventional metadata from `/estacoes/M` returned HTTP 200 during probing.
- [BNDMET](https://bndmet.decea.mil.br/api) is a joint DECEA/INMET platform, with its
  own authentication and catalog. Its [frontend](https://bndmet.decea.mil.br/static/js/main.3e796bfc.chunk.js)
  calls `https://api-bndmet.decea.mil.br/v1` using an `apiKey` header and exposes
  station attributes and per-phenomenon series with `dataInicio`/`dataFinal`.
  An unauthenticated catalog request returned HTTP 401. Verify INMET ownership,
  conventional coverage, variable mappings, limits, and history depth using the
  user's credentials/documentation before choosing it for unattended updates.
- Do not silently switch products when the requested source is unavailable.
  Report the failure and record it; any alternative source must remain explicit
  in provenance and series identity.

## Reference database and application model

Read-only inspection found 389 ANA stations, 51 INMET stations, 1,217,620 values,
and three variables: `rain` (mm), `level` (cm), and `flow` (m3/s). Existing concepts
are useful: `provider`, `station`, `variable`, `observed_series`, and
`observed_value`. Foreign-key checks found no violations.

The reference's series uniqueness is `(station_id, variable_code, state)`, where
state is `raw`, `curated`, or `approved`. It cannot distinguish products,
acquisition types, intervals, statistics, or provider consistency levels.
Observation timestamps have no explicit timezone. There is no request ledger,
per-observation provenance, or synchronization state. The database also has
forecast-asset and flood-reference tables outside this CLI's initial scope.

The application uses a fresh prototype schema aligned with these core entities,
with extra source dimensions and request provenance. It has no migrations or
backward compatibility, and never modifies the reference file. Current SQL names
and constraints are documented in [`docs/database.md`](../docs/database.md).
The responsibilities below also guide the remaining planned workflows:

| Concept | Minimum responsibility |
| --- | --- |
| Provider, station | Provider-qualified text station codes, station type, coordinates, and provider metadata JSON. Preserve leading zeros. |
| Variable | Canonical observation code/unit plus provider parameter mapping and metadata. Distinguish totals, means, extrema, and instantaneous readings. |
| Series | Station, source product, variable, interval/statistic, and provider consistency variant. |
| Observation | Series/time identity, nullable numeric value, source time/value/unit where needed, quality flags, and latest import provenance. Unique identity supports upserts. |
| Request | Local retrieval/import ID, mode, source, selected scope, original and resolved dates, status, timestamps, result counts, and errors. |
| HTTP attempt | Request linkage, sanitized method/URL and non-secret parameters, attempt number, range, status/error, bytes, and timing. Include failed attempts and retries. |
| Manifest entry | Logical artifact identity, requested/actual coverage, filename, response validators, SHA-256, import status/counts, and request linkage. No retained archive payload. |
| Synchronization state | Successful coverage per station/series, associated request, and resumable logical-unit progress. Never derive this solely from the largest observation timestamp. |

A SQLite manifest is sufficient; do not introduce a second authoritative manifest file.
Keep request/attempt/manifest history when values are updated, but do not retain
an observation-revision table. Register local import attempts even though no
HTTP request occurred. Provider ownership and publishing source are separate:
an INMET-operated station downloaded through ANA is still an ANA-source product.

Normalization rules:

- Keep original resolution; do not resample or manufacture missing observations.
- Preserve valid zero values. Missing/sentinel values become NULL only according
  to the relevant field's documented convention; retain original quality flags.
- Support date-only observations without fabricating midnight UTC. Preserve
  source timestamps and record whether the time basis is known or unknown.
  Resolve interval meaning before converting or combining observations.
- Preserve raw/consistent or adopted/detailed distinctions without mapping them
  automatically to the reference database's editorial states.
- Inventory all observation columns/parameter codes. Unmapped fields must be
  reported explicitly; `--variables all` must never silently drop them. Add
  verified mappings before claiming support for that source format.
- Store useful provider metadata and source identifiers, not complete raw CSV
  rows or responses. Reprocessing after a parser change requires re-downloading.

## Proposed broader Rust architecture

The application is a Rust CLI. Its current workflow-oriented structure is
documented in [`docs/architecture.md`](../docs/architecture.md). INMET automatic
annual retrieval, ANA conventional CSV retrieval for seven verified observation
products, and ANA telemetry JSON retrieval/import are implemented. Other source
coverage below remains planned, not a description of current commands.

Start with one Cargo package and a binary calling ordinary library functions:

```text
src/main.rs                                CLI entry point
src/cli.rs                                 arguments, dispatch, lifecycle, and output
src/adapters/ana_hidroweb_conventional.rs ANA conventional retrieval and parsing
src/adapters/ana_hidroweb_telemetry.rs    ANA telemetry retrieval and parsing
src/adapters/inmet_automatic_archives.rs INMET automatic retrieval and parsing
src/db.rs                                  shared SQLite persistence
```

Split a provider file only when its implementation needs it. Do not build a
plugin system, async provider trait hierarchy, workspace of crates, generic job
engine, web interface, or scheduler. Commands must be usable from an external
scheduler later.

Use `reqwest`, `tokio`, `serde`/`serde_json`, and `rusqlite`, plus a small CLI parser,
CSV/ZIP support, SHA-256, and time/encoding handling where the verified formats
require them. Choose current compatible versions and minimum features during
implementation; no dependencies are installed or pinned by this plan. Use safe
Rust, one reusable HTTP client, and a serialized SQLite writer with transactions.

## Proposed CLI contract

`<cli>` is a placeholder; a product name is not required to implement the plan.

```text
<cli> fetch --provider inmet --station-type automatic \
  --stations A001 --mode historical \
  --start 2000-05-07 --end 2000-12-31 --variables all --db observations.sqlite

<cli> fetch --provider ana --station-type conventional \
  --stations all --mode historical \
  --start 1970-01-01 --end now --variables rain,level,flow --db observations.sqlite

<cli> fetch --provider ana --station-type telemetry \
  --stations 65310001 --mode incremental \
  --start latest --end now --variables all --db observations.sqlite

<cli> import --provider inmet --source bdmep --file export.csv \
  --mode historical --start 1961-01-01 --end 2025-12-31 \
  --variables all --db observations.sqlite

<cli> status --db observations.sqlite
```

INMET automatic `fetch` and `status`, plus ANA conventional and telemetry
`fetch`, are implemented. Separate ANA/INMET API adapters and local INMET
conventional import remain planned; their presence in this target contract does
not mean they are available.
Support `--station-type all`, provider-wide station selection, and explicit
variable lists. Reject invalid provider/type combinations and unknown requested
variables. Inspect records and validated export metadata to identify stations
during local import; require missing scope rather than guessing.

Both modes accept explicit dates and the agreed keywords. Historical mode
chooses bulk retrieval; incremental mode refreshes the resolved range using an
appropriate supported source. Users may explicitly request old ranges with
incremental mode; warn over 60 days, then continue. Without a validated recent
source, report publication lag rather than claiming an update through `now`.
Check start/end validity after resolving each stream, before data transfers.
Do not make missing synchronization state a reason to silently omit a station.

## Target retrieval, recovery, and persistence behavior

The initial INMET automatic workflow implements annual artifacts, bounded
streaming import, attempt and manifest recording, retries, serial rate limiting,
validator-based resume, transactional observation/checkpoint commits, and
re-import recovery. The source-specific limits are documented in
`docs/inmet-automatic.md`. The general rules below remain requirements for
provider implementations still planned.

1. Validate arguments, resolve catalog/variables and dates, and record the logical
   request before observation transfers. Register catalog/authentication HTTP
   attempts as well. Redact credentials, email confirmation tokens, signed URL
   parameters, and authorization headers everywhere.
2. Expand selection into provider-sized units: annual INMET archives, ANA station
   or bounded station-batch exports, and verified telemetry date windows. Reuse
   one annual archive across all selected stations/variables.
3. Start conservatively with two in-flight data transfers per provider and at
   least one second between request starts to the same provider. These are client
   defaults, not claimed agency quotas; honor documented stricter limits and
   Retry-After. Serialize telemetry generation until its behavior is verified.
4. Retry transient connection failures, HTTP 408/429, and transient 5xx responses
   with bounded exponential backoff and jitter, at most three retries after the
   first attempt. Refresh an expired token once through shared authentication;
   do not repeatedly retry other authentication, permission, or parsing errors.
   Do not repeat an uncertain archive-generation operation until its retry
   semantics have been verified.
5. Download to a temporary partial file and record each attempt. Resume with
   Range/If-Range only when validators support doing so. Validate Content-Range;
   a full HTTP 200 response requires restarting, never appending. Handle 416 by
   verifying completeness or restarting. Restart if safe byte resumption cannot
   be established. Validate the ZIP and checksum before import.
6. Stream ZIP entries without extracting arbitrary paths. Bound decompression
   and memory use. Reject corrupt/truncated files and unexpected HTML or JSON
   error pages even when HTTP status is 200.
7. Parse/normalize and write bounded transactions per logical import unit. Commit
   values, provenance, completion, and stream checkpoints atomically. A failed
   or not-yet-published interval must not advance the successful checkpoint.
8. Record fetched/parsed/inserted/updated/missing/rejected counts and coverage.
   Keep failed units identifiable. On restart, reconcile interrupted work and
   resume only compatible units; never blindly skip a newly requested scope.
9. Delete temporary source files after successful import for their selected
   scope. If a file is no longer available when work resumes, re-download it.
   Logs and the SQLite manifest remain; no permanent raw archive cache is built.

An unchanged checksum may avoid re-import only for the same completed selection
and parser version. ETags are cache validators, not content checksums. Any
provider-wide catalog, network, or normalization failure must leave an actionable
request status and a nonzero exit code; partial national runs must be visible.

## Implementation milestones and acceptance

INMET automatic archives and ANA conventional retrieval for seven verified
observation products are implemented. Broader station and historical-format
compatibility remains unverified. Check current telemetry status in
[`docs/ana-status.md`](../docs/ana-status.md). INMET conventional BDMEP import
and broader source coverage remain planned.

1. **Foundation and one station end to end:** create the Rust package, minimal
   schema, request/attempt/manifest records, downloader, and INMET annual parser.
   Fetch the verified small 2000 archive and import station A001, with variable
   selection, into a fresh SQLite file. A repeat run must not create duplicate
   observations. Show value counts, time coverage, missing values, request
   results, and provenance. Delete the successful temporary archive.
2. **Complete INMET automatic historical retrieval:** support all stations/years,
   verified weather-variable mappings, station metadata, mutable publication
   coverage, bounded concurrency, retry/rate limiting, interrupted download and
   import recovery, and revised-value upserts. Implement mode/date behavior and
   the 60-day warning as part of this usable milestone.
3. **ANA conventional historical retrieval:** implemented for seven verified
   observation CSV schemas and public direct single-station downloads. The
   selected-file UI route remains unused because it is gated by invisible
   reCAPTCHA. `CurvaDescarga.csv` and `PerfilTransversal.csv` remain outside
   observation-series scope. Broader station coverage and historical source
   formats have not been verified.
4. **ANA telemetry historical import:** implemented for the public generation
   route, which returns inline measurement JSON. The importer preserves source
   offsets and quality-control values, uses bounded date windows, and commits
   successful windows transactionally. Broader station and source coverage
   remains unverified.
5. **INMET conventional imports:** obtain a real BDMEP export, implement local
   import with metadata/time/variable validation, and register import requests.
   The upstream export request and confirmation remain manual.
6. **Separate API adapters and remaining incremental sources:** validate API
   routes, catalog coverage, and limits for the scoped ANA and INMET adapters.
   Demonstrate `latest`/`now` per stream,
   boundary refresh, revised values, publication lag, and failure recovery.

No feature is considered complete merely because its portal control or endpoint
exists.

Use offline fixtures and local HTTP mocks for routine tests. Minimum checks:

- CSV preambles, decimal commas, encoding, valid zero, missing markers, column
  variants, daily/monthly expansion, leap days, and quality/consistency variants.
- Telemetry catalog pagination and public/internal ID mapping; UTC date windows,
  source offsets, null and zero values, quality fields, gaps, revisions, and
  rollback before checkpoint commit.
- Variable selection including `all`; unmapped fields cannot disappear silently.
- SQLite idempotence, revised values and provenance, rollback, failed-request
  records, and checkpoint isolation across stations, variables, and products.
- `latest` without state; per-stream resolution; date-only/timezone handling;
  warnings at exactly 60 versus more than 60 days; deterministic `now` in tests.
- Shared annual downloads, rate/concurrency bounds, retries/Retry-After,
  credential redaction, Range success, ignored Range, changed validators, and
  truncated ZIPs. Interrupted imports must be resumable without duplicates.
- A deliberate live smoke test per implemented source, outside default tests.

Run formatting, linting, and relevant tests for changes to implemented routes.

## Remaining verification, not scope decisions

- ANA station-wide coverage and compatibility with historical format changes.
  The seven parsed schemas are verified against representative retained
  archives, not every station or year. `CurvaDescarga` and `PerfilTransversal`
  remain excluded from observation-series import.
- ANA telemetry station-wide coverage, any unsupported source variants, and
  behavior outside verified date windows.
- A real INMET conventional BDMEP export and its measurement-time semantics.
- Separate ANA/INMET API permissions, quotas, and recent coverage. Also verify
  BNDMET's mapping to INMET stations/variables before any explicit source
  selection.
- Historical format changes and publication coverage of mutable archives.

Retain these as explicit implementation tasks. Do not promise unattended access
or nationwide completeness until the corresponding retrieval has been verified.
