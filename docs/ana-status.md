# ANA HidroWeb retrieval status

The CLI retrieves public **HidroWeb conventional CSV archives** and **telemetry
JSON** for selected stations. Conventional retrieval parses seven verified
observation products: `Chuvas.csv`, `Clima.csv`, `Cotas.csv`,
`Vazoes.csv`, `ResumoDescarga.csv`, `Sedimentos.csv`, and `QualAgua.csv`.
`CurvaDescarga.csv` and `PerfilTransversal.csv` remain outside observation-series
import. `--stations all` is available but has not been run nationwide; archive
compatibility beyond the verified samples remains unverified.

```sh
cargo run -- fetch --provider ana --station-type conventional \
  --stations 74100000 --mode historical \
  --start 1965-01-01 --end 2026-05-31 --variables all \
  --db observations.sqlite
```

The implementation uses public HidroWeb frontend HTTP routes only. It reads the
currently served public signing configuration at runtime, creates the short-lived
request token in memory, sends the verified frontend headers, and disables
redirects. It does not use personal credentials, authenticated HidroWebService
or legacy SOAP routes, browser automation, or CAPTCHA workarounds. This
undocumented frontend interface may change.

## Conventional catalog and routes

The public `dadosHistoricos` catalog returned 40,807 stations during
verification. A live size-100 first page returned 100 items and reported 409
pages; the full catalog was not fetched. A station filter returned one entry.
The implementation validates pagination and stores the verified station name,
municipality, state abbreviation, coordinates, and elevation when supplied.
No nationwide import has been run.

Token-free catalog and archive requests returned HTTP 401. Runtime-token
requests returned HTTP 200 for the catalog and direct single-station archive
route:

```text
GET /rest/api/dadosHistoricos?page={page}&size={size}
GET /rest/api/dadosHistoricos?id={station}&page={page}&size={size}
GET /rest/api/documento/download/files?codigoestacao={station}&tipodocumento=csv&forcenewfiles=N
```

The selected-file UI route is separate, limited to ten stations, and gated by
an invisible reCAPTCHA callback. A one-station probe returned HTTP 504. The CLI
uses individual single-station requests serially and does not call the selected
route. Earlier direct-file requests timed out before a later bounded request
succeeded; this does not establish nationwide availability.

## Parsed products and source meaning

`Chuvas.csv` and `Clima.csv` use monthly rows with daily fields, decimal-comma
values, source status codes, and consistency levels. Rainfall values are in mm.
The parser stores daily readings, monthly totals/maxima/rainy-day counts, and
reported annual totals as separate variables. The annual `TotalAnual` field maps
to `ana_rain_type{type}_annual_total_reported` in mm; `aggregation_year` and the
source reporting month are retained separately. This follows the ANA data
dictionary's annual-rainfall field (p. 35). Climate rows retain parameter and
source hour as separate series dimensions and expand to daily readings and
monthly maximum, minimum, mean, total, and rainy-day count. Source status zero
is retained as a status value and is not treated as a blanket missing-value
rule.

`Cotas.csv` uses centimetres and `Vazoes.csv` uses cubic metres per second.
Their source measurement type or discharge method, `MediaDiaria`, source hour,
and consistency remain distinct. The parser preserves daily and monthly
statistics and annual means as reported. Annual level means retain both their
source reporting month and aggregation year because the archive can report
conflicting values for one aggregation year; the importer does not infer a
single authoritative value. Hourless observations use `date_only`; observations
with source hours use `source_wall_time`, without inventing a UTC offset. A
nonempty daily field for a date that does not exist in its month is omitted and
counted as rejected. Event products accept the observed `HH:MM` field or the
source dummy-date form `01/01/1900 HH:MM`; other prefixes and time formats are
rejected rather than stripped to a plausible-looking clock value.

`ResumoDescarga.csv` contains individual discharge measurements. Its
`NumMedicao` is part of observation identity, so distinct measurements at the
same timestamp coexist. `Cota`, `Vazao`, `AreaMolhada`, `Largura`,
`VelMedia`, and `Profundidade` retain their documented units and the source
meter code, meter label, technician, and consistency.

`Sedimentos.csv` records both sample time (`Data`/`Hora`) and corresponding
liquid-discharge time (`DataLiq`/`HoraLiq`). The dictionary identifies the first
five fields—`Cota`, `Vazao`, `AreaMolhada`, `Largura`, and `VelMedia`—with that
linked liquid-discharge measurement, so those observations use `DataLiq` and
`HoraLiq`. The remaining fields use the sediment sample time and retain the
linked discharge time and measurement number as metadata. `CotaDeMedicao` is
kept at sample time with an explicit `measurement_time_context`; the manual does
not establish a different time basis for that field, and its value can differ
from linked `Cota`. The source measurement number and sample time form the
record key. When duplicate source rows disagree only between blank and numeric
zero for `TemperaturaDaAgua`, the stored value is `NULL`, both raw variants are
retained, and the cell is marked ambiguous rather than choosing one value.

`QualAgua.csv` contains 147 sample-measurement fields and a 147-slot status
vector. The record key retains measurement number, horizontal and vertical
collection positions, and numerically canonicalized depth. Equivalent numeric
spellings identify the same sample; the original depth text remains in the
`source_depth` metadata. Blank depth stays missing, while nonnumeric and
non-finite depth values are rejected. Numeric values, blank values, source
statuses, and sampling conditions remain separate. Duplicate rows with the
same sample values but different statuses retain the distinct status variants.
The manual verifies `Salmonelas` and `Colifagos` as `NMP/100 mL`,
`AlcalinidadeTotal` as `mg/L as CaCO3`, and `Detergentes` as `mg/L as LAS`;
`SolSedimentaveis` is `mg/L` in this manual. Parameters whose units are not
verified in the manual are explicitly stored as `unit_unverified` and listed
in an import warning. No unit is inferred for them.

The [official ANA Hidro data dictionary](https://www.ana.gov.br/arquivos/infohidrologicas/cadastro/OrientacoesParaEnvioDosDadosHidrologicosColetadosDuranteaResolucaoANEEL_396_1998.pdf)
defines rainfall on p. 35; Cotas on pp. 25–27; Vazoes on pp. 29–31; QualAgua
units across pp. 41–49; ResumoDescarga on pp. 49–50; and Sedimentos on
pp. 50–52.

## Observation identity and SQLite

Schema version 2 adds `source_record_key` to observation identity:
`(series_id, observed_at, source_record_key)`. This lets measurements from one
source series and timestamp coexist while repeated imports of the same source
record update its value and provenance. Summary records key on `NumMedicao`;
sediment records key on `NumMedicao` plus sample timestamp; water-quality
records key on measurement number, collection positions, and canonical numeric
depth. Existing
version-1 observations migrate with empty record keys, preserving their rows and
old identity. A migration check on a 97,512-observation INMET database matched
the digest over every legacy observation column after migration. Databases
created with the earlier raw-spelling QA depth key are not rewritten; use a
fresh database and re-import to avoid keeping both old and canonical keys.

## Verification and limits

Two retained public archive samples were parsed offline and independently
compared with the generated SQLite data. The rainfall/climate comparison matched
all 17,798 expected observations. The 74100000 sample comparison matched all
112,931 Cotas/Vazoes cells and all 74,270 discharge-summary, sediment, and
water-quality cells. Each comparison had zero missing, extra, or mismatched
identities or values; SQLite integrity checks passed and foreign-key checks
reported no errors. The acceptance exercised seven supported CSV schemas, not
all stations, years, or historical format variants. The sample archives and
acceptance databases are generated run artifacts under the ignored `runs/`
directory, not application fixtures.

The supported sample archive also contains `CurvaDescarga.csv` and
`PerfilTransversal.csv`. Those products are outside observation-series import.
Unknown source products and archives with no supported observation CSV fail
rather than being reported as successful imports.

### Telemetry

The CLI reads the public telemetry catalog at `/rest/api/estacaotelemetrica`
and maps each public `codigoEstacao` to its separate internal `id`. It requests
measurements directly from `/rest/api/documento/gerarTelemetricas` with
`tipoArquivo=3`; the verified endpoint returns `medicoes` JSON inline, so the
CLI does not download the optional ZIP. Requests use the public frontend's
runtime-generated short-lived token and shared bounded GET, retry, and rate
limiting behavior. No personal credentials or CAPTCHA tokens are used.

The importer supports `ana_telemetry_rainfall` (mm), `ana_telemetry_level`
(cm), and `ana_telemetry_discharge` (m3/s). Their interval and statistic are
recorded as `as_published`: the response does not establish cadence or whether
the values are instantaneous readings, aggregates, or another statistic. The
importer retains source timestamps including their original offset, normalizes
`observed_at` to UTC, and stores each original quality-control value in
`quality_flags`. Numeric zero remains zero, null remains missing, and the
importer does not fill gaps or infer an accumulation duration.

It retrieves one station at a time. To cover UTC calendar dates despite ANA's
calendar-based handling of request bounds, each assigned UTC window spans at
most 88 days and its remote request is padded by one calendar day at both ends;
the remote interval remains at most 90 elapsed days. Returned values are
filtered to each assigned UTC window and that series' resolved start, so the
padding does not duplicate observations between windows or assume a station
timezone. A completed station reports selected series with no observations and
series whose latest UTC observation date precedes the requested end date.
Empty windows do not create observations or advance a checkpoint.

`--start latest` re-reads each selected series' latest successfully imported UTC
boundary date and requires a local checkpoint for every selected
station/series. The catalog's `ultimaAtualizacao` is station metadata, not a
measurement update cursor; the retained sample says 2022-05-26 even though the
measurement payload includes 2026 observations. The telemetry response supplies
no per-measurement correction cursor, so `latest` cannot detect revisions to
older dates. Re-import an explicit historical range to refresh older records.
Incremental ranges longer than 60 days warn and continue.

Example:

```sh
cargo run -- fetch --provider ana --station-type telemetry \
  --stations 65310001 --mode historical \
  --start 2026-10-20 --end 2026-10-20 --variables all \
  --db observations.sqlite
```

For stations `65310001` and `65260001` (internal IDs `261451040` and
`263550450`), a 90-day generation sample for 2026-07-23 through 2026-10-21
matched 12,945 JSON and ZIP measurement values across 4,315 timestamps,
including four null values. JSON retains quality-control fields and source
offsets; CSV omits quality-control fields and renders UTC-03 timestamps. The
application's parser and database path are fixture-tested, including the
padded UTC-day boundary. No nationwide telemetry run has been performed. Other
source variants and coverage outside the verified window remain unverified.

The older selected-file UI route for conventional station archives remains
separate, limited to ten stations, and gated by an invisible reCAPTCHA callback;
it returned HTTP 504 and is not used by the CLI. Separate ANA HidroWebService
and INMET API adapters are scoped follow-up work and are not implemented here;
this implementation does not use personal API credentials.
