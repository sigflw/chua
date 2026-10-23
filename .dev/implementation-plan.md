# Implementation plan

Scope agreed on 2026-10-22; implementation state updated on 2026-10-23.
Milestones 1 and 2 are
implemented for INMET automatic annual archives. ANA conventional retrieval
now parses the seven verified observation products in the representative
archives; compatibility beyond those source samples and nationwide coverage
remain unverified. ANA telemetry is unsupported because no compliant public
frontend download path was verified. See [milestone 1–2 evidence](milestones-1-2.md)
and [milestone 3–4 evidence](milestones-3-4.md).

The user selected **public HTTP only** for ANA. Do not use personal credentials
or an authenticated-service fallback for this task. A different source requires
an explicit scope change; the API documented below is background only.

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
- For ANA in this task, use only public HidroWeb frontend HTTP routes, including
  its runtime-generated short-lived public request token. Do not use personal
  credentials, authenticated HidroWebService endpoints, browser automation, or
  CAPTCHA workarounds. Any authenticated-service fallback is a future option
  requiring an explicit scope change.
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
The full retained-source comparisons and current limits are recorded in
`.dev/milestones-3-4.md`.

The event products preserve measurement identity in schema version 2's
`source_record_key`, allowing multiple measurements at one series timestamp
while repeat imports update the matching source record. Sedimentos uses the
linked liquid-discharge timestamp for `Cota`, `Vazao`, `AreaMolhada`,
`Largura`, and `VelMedia`; other fields retain sample time. QualAgua retains
the 147-slot status vector and marks dictionary units that remain unverified
instead of guessing. The official dictionary and field-specific details are
summarized in [`docs/ana-status.md`](../docs/ana-status.md).
QualAgua's identity key canonicalizes finite numeric depth while preserving
the source spelling in observation metadata. Existing v2 databases created
before that key correction need a fresh import; their raw-spelling keys are not
rewritten automatically.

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
The final evidence and artifact paths are in `.dev/milestones-3-4.md`.

### ANA telemetry: generated public HidroWeb archives

The public frontend generation and download actions use these routes:

```text
GET /rest/api/documento/gerarTelemetricas?codigosEstacoes={codes}&tipoArquivo={format}&periodoInicial={timestamp}&periodoFinal={timestamp}
GET /rest/api/documento/baixarTelemetricas?codigosEstacoes={codes}
```

On 2026-10-22, `estacaotelemetrica?size=10&page=0` returned HTTP 200 with
6,582 stations. The frontend offers text format 2 and CSV format 3 and serializes
dates as ISO timestamps. One one-day CSV generation request for station
`15455300` returned HTTP 200 with `application/json`, no declared content
length, and a response larger than a 16 KiB inspection cap. Its body was not
parsed; HTTP 200 does not establish semantic success or generation completion.
The frontend does not establish a maximum window or expose a completion poll.
Generation was not repeated. The separate download action runs through an
invisible reCAPTCHA callback. No challenge was solved, emulated, or bypassed.
Milestone 4 is incomplete; no telemetry data or parser is implemented.

### Authenticated API background (not authorized for this task)

The [HidroWebService Swagger](https://www.ana.gov.br/hidrowebservice/swagger-ui/index.html)
documents separate API routes and window limits. They are not a fallback in the
current public-HTTP-only scope. Any future use requires an explicit scope change
and separate review of credentials, permissions, and provenance. The legacy
service notice advertises retirement; it is not used as the foundation.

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

## Reference database and proposed model

Read-only inspection found 389 ANA stations, 51 INMET stations, 1,217,620 values,
and three variables: `rain` (mm), `level` (cm), and `flow` (m3/s). Existing concepts
are useful: `provider`, `station`, `variable`, `observed_series`, and
`observed_value`. Foreign-key checks found no violations.

The current series uniqueness is `(station_id, variable_code, state)`, where
state is `raw`, `curated`, or `approved`. It cannot distinguish products,
acquisition types, intervals, statistics, or provider consistency levels.
Observation timestamps have no explicit timezone. There is no request ledger,
per-observation provenance, or synchronization state. The database also has
forecast-asset and flood-reference tables outside this CLI's initial scope.

Create a new schema with migrations, rather than migrating the reference file:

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

Finalize SQL names and indexes when implementing the first workflow. A SQLite
manifest is sufficient; do not introduce a second authoritative manifest file.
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

The implementation is a single binary with `src/main.rs`, `src/cli.rs`,
`src/db.rs`, `src/inmet.rs`, and `src/ana.rs`, using blocking `reqwest` and a
schema-version migration in code. INMET automatic annual retrieval and ANA
conventional CSV retrieval for the seven verified observation products are
implemented. Other modules and dependencies below remain proposals, not a
description of current code.

Start with one Cargo package and a binary calling ordinary library functions:

```text
src/main.rs            CLI entry point
src/cli.rs             argument parsing and command dispatch
src/model.rs           shared station, series, observation, and request types
src/download.rs        HTTP client, bounded transfers, retry/rate/resume behavior
src/normalize.rs       shared units, missing values, and time validation
src/db.rs              migrations, request ledger, upserts, and checkpoints
src/providers/mod.rs   explicit provider dispatch
src/providers/ana.rs   ANA endpoints, export selection, and parsing
src/providers/inmet.rs INMET archive retrieval and format-specific import
migrations/            versioned SQLite schema
tests/fixtures/        small representative, non-secret source excerpts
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
  --stations 15400000 --mode incremental \
  --start latest --end now --variables all --db observations.sqlite

<cli> import --provider inmet --source bdmep --file export.csv \
  --mode historical --start 1961-01-01 --end 2025-12-31 \
  --variables all --db observations.sqlite

<cli> status --db observations.sqlite
```

INMET automatic `fetch` and `status`, plus ANA conventional `fetch`, are
implemented. ANA telemetry and local INMET conventional import remain planned;
their presence in this target contract does not mean they are available.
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

Milestones 1 and 2 are implemented for INMET automatic archives. Verified
evidence, exact counts, and known limits are recorded in
`.dev/milestones-1-2.md`. Milestone 3 is implemented for the seven verified
observation products in representative ANA conventional archives; broader
station and historical-format compatibility remains unverified. Milestone 4 is
incomplete because telemetry archive download and completion are unverified.
Both are recorded in `.dev/milestones-3-4.md`; milestones 5 and 6 remain
planned.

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
4. **ANA telemetry historical retrieval:** incomplete. A small generation call
   returned HTTP 200 but its JSON body was not parsed, so semantic success is
   unknown. The UI download action is gated by invisible reCAPTCHA. Do not repeat
   uncertain generation or bypass the challenge. An alternative authenticated
   API is outside current scope and requires an explicit scope change.
5. **INMET conventional imports:** obtain a real BDMEP export, implement local
   import with metadata/time/variable validation, and register import requests.
   The upstream export request and confirmation remain manual.
6. **Incremental source completion:** validate public routes for supported
   providers, catalog coverage, and limits. Any authenticated ANA service
   requires an explicit scope change. Demonstrate `latest`/`now` per stream,
   boundary refresh, revised values, publication lag, and failure recovery.

The full foundation includes all station types; milestones keep implementation
reviewable and make unverified sources visible. No feature is considered complete
merely because its portal control or endpoint exists.

Use offline fixtures and local HTTP mocks for routine tests. Minimum checks:

- CSV preambles, decimal commas, encoding, valid zero, missing markers, column
  variants, daily/monthly expansion, leap days, and quality/consistency variants.
- Variable selection including `all`; unmapped fields cannot disappear silently.
- SQLite idempotence, revised values and provenance, rollback, failed-request
  records, and checkpoint isolation across stations, variables, and products.
- `latest` without state; per-stream resolution; date-only/timezone handling;
  warnings at exactly 60 versus more than 60 days; deterministic `now` in tests.
- Shared annual downloads, rate/concurrency bounds, retries/Retry-After,
  credential redaction, Range success, ignored Range, changed validators, and
  truncated ZIPs. Interrupted imports must be resumable without duplicates.
- A deliberate live smoke test per implemented source, outside default tests.

Run formatting, linting, and relevant tests when code exists. This documentation
bootstrap does not add a Cargo package, migrations, dependencies, or tests.

## Remaining verification, not scope decisions

- ANA station-wide coverage and compatibility with historical format changes.
  The seven parsed schemas are verified against representative retained
  archives, not every station or year. `CurvaDescarga` and `PerfilTransversal`
  remain excluded from observation-series import.
- ANA telemetry archive contents, supported date windows, completion and expiry,
  time semantics, and a compliant public download path that does not bypass
  reCAPTCHA.
- A real INMET conventional BDMEP export and its measurement-time semantics.
- If the scope changes: authenticated API permissions/quotas and recent
  coverage. Also verify BNDMET's mapping to INMET stations/variables before any
  explicit source selection.
- Historical format changes and publication coverage of mutable archives.

Retain these as explicit implementation tasks. Do not promise unattended access
or nationwide completeness until the corresponding retrieval has been verified.
