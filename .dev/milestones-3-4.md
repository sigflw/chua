# Milestones 3 and 4: ANA conventional and telemetry

As of 2026-10-23, **milestone 3 is implemented for the verified conventional
observation-product scope**: seven CSV products parse into source-specific
series and their representative archives compare exactly with imported
SQLite values. This is not a nationwide compatibility claim; only the retained
737039 and 74100000 archives were used for full-source comparisons.
**Milestone 4 remains incomplete.** One telemetry archive-generation response
returned HTTP 200 but exceeded the 16 KiB inspection cap and was not parsed. The
separate UI download action is gated by invisible reCAPTCHA. The request was not
repeated and no challenge or alternate service was used.

The agreed ANA scope is **public HidroWeb frontend HTTP routes only**. No
personal credentials, authenticated fallback, legacy SOAP route, browser
automation, CAPTCHA solving, or challenge bypass was used. Runtime signing
configuration and generated request tokens are held in memory and are not
written to the repository, fixtures, manifests, databases, or logs.

## Conventional catalog and route evidence

The public conventional catalog returned 40,807 stations during verification.
A live size-100 first page returned 100 items and reported 409 total pages; the
full catalog was not fetched. The implementation validates page numbers,
counts, totals, last-page flags, and duplicate IDs. Catalog fields include
station name, municipality, state, latitude, longitude, and altitude. Verified
metadata is stored when present. The nationwide route is available but no
nationwide import has been run.

The frontend's direct single-station route is:

```text
GET /rest/api/dadosHistoricos?page={page}&size={size}
GET /rest/api/dadosHistoricos?id={station}&page={page}&size={size}
GET /rest/api/documento/download/files?codigoestacao={station}&tipodocumento=csv&forcenewfiles=N
```

Token-free catalog and archive requests returned HTTP 401. Runtime-token
requests returned HTTP 200 for catalog and direct archive retrieval. Early
single-station archive requests timed out before later bounded requests
succeeded. The separate selected-file UI action has a ten-station limit, an
invisible reCAPTCHA callback, and returned HTTP 504 in a one-station probe. It
is not used by the CLI, which requests station archives serially.

## Verified product coverage

The retained source archive for `737039` is 28,907 bytes (SHA-256
`16049e3b06d9809cf9eb6c3d65bba5701f084281d0ac35b19d3ed670e7a81b4b`). It
contains `Chuvas.csv` and `Clima.csv`, with 111 rainfall and 394 climate monthly
rows. The retained `74100000` archive is 230,276 bytes (SHA-256
`b277c488deaff23050f9561e75f927041fb6ae63a88b17e5bbbd91faf0747c8b`). It
contains 2,585 Cotas rows, 752 Vazoes rows, 524 ResumoDescarga rows, 87
Sedimentos rows (86 unique sample records), and 489 QualAgua rows (478 unique
samples), plus `CurvaDescarga.csv` and `PerfilTransversal.csv`.

Seven observation schemas now parse: `Chuvas`, `Clima`, `Cotas`, `Vazoes`,
`ResumoDescarga`, `Sedimentos`, and `QualAgua`. `CurvaDescarga` and
`PerfilTransversal` are excluded from observation-series import as agreed.
Unknown files and archives with only unsupported products fail instead of
being reported as successful imports. `--variables all` names the two excluded
products in its warning.

The [official ANA data dictionary](https://www.ana.gov.br/arquivos/infohidrologicas/cadastro/OrientacoesParaEnvioDosDadosHidrologicosColetadosDuranteaResolucaoANEEL_396_1998.pdf)
verifies rainfall `TotalAnual` in mm (p. 35); Cotas in cm (pp. 25–27); Vazoes
in m3/s (pp. 29–31); QualAgua units (pp. 41–49); ResumoDescarga fields and
units (pp. 49–50); and Sedimentos fields and units (pp. 50–52). Annual rainfall
totals are separate reported values with aggregation year and source-reporting
month retained. Annual level means similarly keep the source reporting month
and aggregation year instead of being collapsed when reports conflict.

For Sedimentos, `Data`/`Hora` identify the sample and `DataLiq`/`HoraLiq`
identify its corresponding liquid-discharge measurement. The dictionary links
`Cota`, `Vazao`, `AreaMolhada`, `Largura`, and `VelMedia` to that liquid
measurement; those five fields use the linked timestamp. Other fields use the
sample time. `CotaDeMedicao` remains at sample time with explicit
`measurement_time_context` because the manual does not establish a different
time basis for it. A verified sample demonstrates why this distinction matters:
linked `Cota` is 175 at 15:23 while `CotaDeMedicao` is 169 at the 16:35 sample.

QualAgua retains its 147 measurement fields and 147-slot source status vector.
Verified units include `Salmonelas` and `Colifagos` as `NMP/100 mL`,
`AlcalinidadeTotal` as `mg/L as CaCO3`, `Detergentes` as `mg/L as LAS`, and
`SolSedimentaveis` as `mg/L`. Fields whose units are absent from the manual use
the explicit `unit_unverified` marker and appear in an import warning. Duplicate
sample records with matching values but different status vectors retain the
sorted distinct status variants. A Sedimentos duplicate with blank versus zero
`TemperaturaDaAgua` stores NULL plus both raw variants; it is marked ambiguous
rather than resolved by assumption.

## Identity, revisions, and migration

Schema version 2 adds `source_record_key` to observation identity:
`(series_id, observed_at, source_record_key)`. Summary measurements use
`NumMedicao`; Sedimentos uses `NumMedicao` and sample timestamp; QualAgua uses
measurement number, horizontal/vertical collection positions, and numeric
canonical depth. The original depth spelling remains in `source_depth`
metadata. Event-hour parsing accepts `HH:MM` and the observed dummy-date form
`01/01/1900 HH:MM`, and rejects other prefixes. This preserves separate source
records sharing a timestamp while allowing the same source record to update on
re-import. Existing v1 values migrate with empty keys.

An import regression with Summary measurements 233 and 234 at one timestamp
verified both records coexist. A subsequent `--start latest` import revised
one value and updated both records without inserting duplicates; a repeated
import left the row count unchanged. A separate 147-cell QualAgua regression
changed the raw depth from `0,5` to `0,50`; it updated all existing identities,
inserted no duplicates, and retained `0,50` as the new raw metadata.

The real 97,512-row v1 INMET database was copied under `runs/` and opened by the
production migration code. The v2 copy has the same SHA-256 digest over all
legacy observation columns, zero nonempty legacy record keys, SQLite integrity
`ok`, and no foreign-key errors. The reference database
`scratch/history.sqlite` remains unchanged; its SHA-256 is
`920d3ffce9a6e926b47321f7408f319224f35cf031b13eae5ffaf0c47852c699`.
An existing v2 database populated before QA depth-key canonicalization is not
rewritten automatically. Use a fresh database and re-import rather than
keeping both the older raw-spelling key and the canonical key.

## Full-source parser acceptance

The retained archives were parsed offline using an ignored scratch harness
under `runs/ana-acceptance/`; no production import command or environment hook
was added. The harness imported into fresh SQLite databases under `runs/`.
Independent source comparators reported:

- Rainfall and climate: 17,798 expected and actual observations, zero missing,
  extra, or mismatched values, identities, source text, statuses, or time bases.
- Cotas and Vazoes: 112,931 expected and actual cells, zero missing, extra, or
  mismatched values, identities, source text, statuses, or time bases.
- ResumoDescarga, Sedimentos, and QualAgua: 74,270 expected and actual cells,
  zero missing, extra, or mismatched values, identities, source text, statuses,
  ambiguity variants, linked timestamps, and documented units.

All three SQLite checks reported integrity `ok` and zero foreign-key errors.
The source comparators include nulls, numeric zeros, raw source values, source
statuses, and time meaning. The campaign comparison also confirms there is no
leak of Sedimentos temperature ambiguity flags into later fields. These checks
verify the retained sample archives, not all stations, years, or source-format
versions.

## Telemetry evidence and blocker

The public telemetry catalog `GET /estacaotelemetrica?size=10&page=0` returned
HTTP 200 and reported 6,582 stations. One one-day CSV generation request for
station `15455300`, from `2025-01-01T00:00:00.000Z` through
`2025-01-02T00:00:00.000Z`, returned HTTP 200 with `application/json`, no
`Content-Length`, and a body larger than the 16 KiB inspection cap. The body was
not parsed, so semantic acceptance, errors, completion, returned contents,
date-window limits, and time meaning remain unknown. Generation was not
repeated.

The separate `baixarTelemetricas` UI action is called through an invisible
reCAPTCHA callback. No download request was made, and no challenge was solved,
emulated, or bypassed. No compliant public frontend download path is verified;
telemetry data and a parser are not implemented. Other public services are
outside the agreed scope. Milestone 4 remains incomplete.

## Checks and evidence paths

```text
cargo fmt --all -- --check                         passed
cargo test --locked                                47 passed, 0 failed
cargo clippy --locked --all-targets -- -D warnings passed
```

The retained ZIPs, scratch acceptance harness, acceptance databases, comparison
scripts, and v1 migration copy live under the ignored `runs/` directory. The
current behavior summary is in [ANA source status](../docs/ana-status.md); the
parent-owned implementation report records final review status.
