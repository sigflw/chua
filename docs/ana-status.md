# ANA HidroWeb retrieval status

The CLI retrieves public **HidroWeb conventional CSV archives** for selected
stations and from the paginated conventional-station catalog. It parses seven
verified observation products: `Chuvas.csv`, `Clima.csv`, `Cotas.csv`,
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

ANA telemetry retrieval is unsupported. One one-day CSV generation request for
station `15455300` returned HTTP 200 with an `application/json` body larger than
the 16 KiB inspection cap. The body was not parsed; semantic success,
completion, and returned data remain unknown. The separate UI download action
uses an invisible reCAPTCHA callback. The request was not repeated, and no
challenge was solved, emulated, or bypassed. No compliant public frontend
HTTP download path has been verified, so no telemetry parser or importer is
implemented. Other public services are outside the agreed scope.

Current route evidence, source artifacts, and completion status are recorded in
the [milestone 3–4 evidence](../.dev/milestones-3-4.md) and the
[ANA completion note](../.dev/ana-completion.md).
