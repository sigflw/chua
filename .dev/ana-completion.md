# ANA milestones 3–4 completion note

**Milestone 3 is implemented for the seven verified conventional observation
products. Milestone 4 remains incomplete.** Current user-facing behavior and
source meaning are documented in [`docs/ana-status.md`](../docs/ana-status.md);
route evidence and source comparisons are in
[`milestones-3-4.md`](milestones-3-4.md).

The ANA importer now parses Chuvas, Clima, Cotas, Vazoes, ResumoDescarga,
Sedimentos, and QualAgua. CurvaDescarga and PerfilTransversal remain excluded
from observation-series import. Schema version 2 records a source record key
alongside each observation timestamp. That lets separate measurements at one
timestamp coexist and lets repeated imports revise only the matching source
record. The v1 migration keeps existing observations on the empty-key identity.

The parser now retains annual rainfall totals as reported with the aggregation
year and source-reporting month. Sedimentos values linked by the ANA dictionary
to liquid discharge use `DataLiq`/`HoraLiq`; the other fields use sample time.
`CotaDeMedicao` stays at sample time with an explicit time-context marker because
the manual does not establish a separate timestamp for it. QualAgua keeps each
measurement's source status, including distinct status variants on duplicate
samples. Dictionary-verified units are mapped, and unavailable units remain
explicitly `unit_unverified`. A source duplicate with blank/zero
`TemperaturaDaAgua` remains NULL with both raw variants retained.
QualAgua depth identity validates finite numeric input and canonicalizes
equivalent decimal spellings for the key only; `source_depth` retains the raw
field. Event times accept only `HH:MM` or the source's `01/01/1900 HH:MM`
form. A focused revision test changes depth from `0,5` to `0,50` and confirms
that the same 147 sample cells update without new identities.

Two retained public archives were imported offline through the parser and
SQLite application path. Independent comparators matched 17,798 rainfall and
climate observations, 112,931 Cotas and Vazoes cells, and 74,270 campaign
measurement cells with no missing, extra, or mismatched values or identities.
SQLite integrity and foreign-key checks passed for each acceptance database.
A regression verifies same-time source measurements, `--start latest` value
revisions, and repeat-import idempotence. The production migration code was run
against a fresh copy of a real 97,512-row v1 database; all legacy observation
columns matched the saved digest after migration. `scratch/history.sqlite`
remains unchanged.

Checks run after these changes:

```text
cargo fmt --all -- --check                         passed
cargo test --locked                                47 passed, 0 failed
cargo clippy --locked --all-targets -- -D warnings passed
```

No nationwide import or all-history format sweep was run. The seven source
schemas are verified against the two retained station archives only.
Schema version 2 does not rewrite existing water-quality keys from the earlier
raw-depth spelling; use a fresh database and re-import rather than mixing both
key representations.

Telemetry remains unsupported within the authorized public HidroWeb frontend
HTTP scope. The one small generation request returned HTTP 200 with a JSON body
larger than 16 KiB; its body was not parsed and the request was not repeated.
The separate UI download action is invisible-reCAPTCHA gated, and no compliant
public frontend download path has been verified. No authenticated API, legacy
SOAP route, CAPTCHA solving, or alternate provider was used.
