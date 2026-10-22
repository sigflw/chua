# Implementation plan

Scope agreed and sources investigated on 2026-10-22. This is a documentation
bootstrap; creating the Rust application is the next phase.

## Agreed behavior

- Cover ANA conventional and telemetry stations and INMET automatic and
  conventional stations. Prefer bulk historical exports and direct HTTP.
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
- Initially accept manually requested INMET conventional BDMEP exports. Do not
  automate email or introduce browser automation.
- Use a fresh SQLite database. Leave `scratch/history.sqlite` unchanged.

## Source investigation

“Verified” below refers to direct inspection or an HTTP probe during this session,
not a complete compatibility or coverage test. No personal API credentials were
used and no BDMEP export request was submitted.

### ANA conventional: HidroWeb ZIP exports

The [HidroWeb historical-series page](https://www.snirh.gov.br/hidroweb/serieshistoricas)
offers station archives in CSV, TXT, and MDB formats. Prefer CSV inside ZIP.

The [deployed frontend](https://www.snirh.gov.br/hidroweb/14.4f66dc6358238087b30e.js)
currently uses these routes below `https://www.snirh.gov.br/hidroweb/rest/api/`:

```text
GET dadosHistoricos?id={station}&page={page}&size={size}
GET documento/download/files?codigoestacao={station}&tipodocumento=csv&forcenewfiles=N
GET documento/download/selectedfiles?listaestacao={station}&listaestacao={station}&tipodocumento=csv
```

- Verified station metadata retrieval and a 28,907-byte ZIP download for station
  `737039`, containing `737039_Chuvas.csv` and `737039_Clima.csv`.
- The frontend limits selected-station batches to ten; respect that limit.
  Multi-station archive retrieval itself remains untested.
- Requests without portal authentication returned HTTP 401. Reproducing the
  public frontend's short-lived request-token mechanism returned HTTP 200.
  This is separate from personal HidroWebService credentials. Keep this logic
  isolated and reverify it before implementation; it is an internal portal
  mechanism, not a documented stable API contract. Never persist signing
  material or request tokens in source, logs, or manifests.
- The inspected rainfall file has a descriptive preamble, semicolon-delimited
  monthly rows, daily columns, decimal commas, consistency levels, and daily
  status flags. Climate rows additionally distinguish parameter and hour.
  Preserve meaningful distinctions while expanding monthly rows into observations.
- Inspect other station exports for level/discharge and additional observation
  variables before declaring parser coverage complete. Validate encoding rather
  than assuming UTF-8.
- Byte-level resume support was not established for this route. Resume completed
  logical units even when a single interrupted ZIP must restart.

### ANA telemetry: generated HidroWeb archives

The [deployed document service](https://www.snirh.gov.br/hidroweb/3.3ae7a43ed7b9406d512b.js)
and historical-series frontend use:

```text
GET documento/gerarTelemetricas?codigosEstacoes={codes}&tipoArquivo={format}&periodoInicial={timestamp}&periodoFinal={timestamp}
GET documento/baixarTelemetricas?codigosEstacoes={codes}
```

Archive generation parameters, supported formats, interval limits, completion
behavior, expiry, and response contents still need a small live probe. The
frontend includes reCAPTCHA components; do not assume the verified conventional
request flow establishes telemetry behavior. Check whether simultaneous generation
requests for the same stations interfere before enabling parallel generation.

ANA's [Hidro-Telemetria guidance](https://www.snirh.gov.br/hidrotelemetria/Default.html)
recommends HidroWeb for historical downloads on performance grounds.

### ANA authenticated API: alternative and incremental route

The [HidroWebService Swagger](https://www.ana.gov.br/hidrowebservice/swagger-ui/index.html)
documents conventional rainfall, level, and discharge series with windows limited
to 366 days, and adopted/detailed telemetry series with windows limited to 30 days.
Use those limits for these API routes, not as assumed HidroWeb ZIP limits.

The [2026-02-20 manual](https://www.gov.br/ana/pt-br/assuntos/monitoramento-e-eventos-criticos/monitoramento-hidrologico/orientacoes-manuais/manuais/manual-hidrowebservice_publica.pdf/@@download/file)
documents 60-minute authentication tokens and warns against frequent authentication.
Reuse tokens and refresh centrally rather than independently in every worker.
The user has API credentials; authenticated retrieval remains untested.

The [legacy-service notice](https://telemetriaws1.ana.gov.br/EstacoesTelemetricas.aspx)
advertises retirement on 2026-06-30 and a delayed secondary database. Do not use
the legacy ASMX service as the foundation even if an endpoint still responds.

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

## Small Rust architecture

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

These examples describe the target interface, not commands currently available.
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

## Retrieval, recovery, and persistence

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
3. **ANA conventional historical retrieval:** reverify portal authentication and
   current routes; add CSV parsers with daily expansion and quality/consistency
   separation. Verify level/discharge as well as rainfall, multiple climate
   parameters, and station batches before scaling nationwide.
4. **ANA telemetry historical retrieval:** probe small generated exports, establish
   safe windows and generation/download semantics, then implement the same
   normalized import, request ledger, and recovery behavior. If portal retrieval
   cannot be made reliable over HTTP, document that result and use the explicit
   authenticated API with its documented windows and provenance.
5. **INMET conventional imports:** obtain a real BDMEP export, implement local
   import with metadata/time/variable validation, and register import requests.
   The upstream export request and confirmation remain manual.
6. **Incremental source completion:** validate ANA authenticated methods and
   BNDMET/INMET API access for recent observations, catalog coverage, and limits.
   Add supported routes explicitly. Demonstrate `latest`/`now` per stream,
   boundary refresh, revised values, publication lag, and recovery of failures.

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

- ANA telemetry generation, format, temporal limits, concurrency, and expiry.
- ANA level/discharge and additional observation export variations; station-code
  relationships across conventional and telemetry products.
- A real INMET conventional BDMEP export and its measurement-time semantics.
- Authenticated API documentation/permissions, quotas, recent coverage, and
  BNDMET's mapping to INMET stations/variables.
- Historical format changes and publication coverage of mutable archives.

Retain these as explicit implementation tasks. Do not promise unattended access
or nationwide completeness until the corresponding retrieval has been verified.
