# Milestones 1–4 implementation and review report

> **Fresh continuation (2026-10-23):** The user requested a new `gpt-6-luna` agent at `max` reasoning to finish milestones 3–4, with at most **two correction rounds** after its initial handoff. That agent completed the tested conventional implementation after **one correction round of the maximum two**. The second round was not needed. Older final-check sections below describe earlier checkpoints. Generated test/run artifacts now belong under ignored `runs/`, as recorded in `AGENTS.md`.

> **Historical interruption:** The earlier tree had 42 passing tests but failed formatting/Clippy and had two sediment defects. Those defects are resolved by the fresh continuation recorded at the end of this report.

Status on 2026-10-23: **milestones 1–3 implemented and accepted within the documented verified source formats; milestone 4 blocked and incomplete.** All four requested milestones are therefore not complete. The fresh continuation used offline retained exports, with no new provider download or telemetry operation.

| Milestone | Result | Evidence |
| --- | --- | --- |
| 1: foundation and one station | Accepted | Rust CLI, fresh SQLite schema, ledgers, live A001 import and repeat |
| 2: INMET automatic history | Accepted within documented verified formats | 17 mappings, annual/station selection, recovery/retries, per-stream state, revisions, 2000/2025 fixtures |
| 3: ANA conventional history | Accepted for seven verified CSV schemas | Public catalog/direct downloads; all seven observation products; 204,999 source-matched observations; stable event identities and revisions |
| 4: ANA telemetry history | Blocked/incomplete | Public download action is challenge-gated; no verified export format or completion semantics |

Two sequential `gpt-6-luna` / `max` / Ponytail full agents were used. Agent 1 passed review before agent 2 started. Agent 1 used **one correction round out of the maximum three**. Agent 2 passed its initial supported-scope checks in round 1 and was interrupted during round 2. On 2026-10-23 the user requested a fresh Luna/max/Ponytail full agent with a new limit of two correction rounds; it completed the conventional work in one round. No commit was created.

## Requested workflow and constraints

- Baseline: commit `8e4c810065f17fc696accdd18ebccfacac2c1fb2`; the user's repository restructuring is preserved.
- Run two `gpt-6-luna` agents at `max` reasoning sequentially, under Ponytail full instructions.
- Agent 1 implements milestones 1–2. Start agent 2 for milestones 3–4 only after agent 1 passes review.
- Allow at most three parent-requested correction rounds per agent, after its initial implementation.
- Use public HTTP only, without personal ANA credentials or an authenticated fallback.
- Limit live acceptance to small representative downloads; do not run a nationwide historical import.
- Preserve the reference database. Initial SHA-256 of `scratch/history.sqlite`: `920d3ffce9a6e926b47321f7408f319224f35cf031b13eae5ffaf0c47852c699`.

## Review criteria

Review actual implementation and focused tests against `.dev/implementation-plan.md`, including variable mapping, temporal semantics, provenance, idempotence, revisions, publication coverage, per-stream synchronization, bounded resources, retries, resumable work, and failure reporting. Run formatting, linting, and tests when code is ready. A source endpoint or parser stub alone does not satisfy a milestone.

## Initial source checks

- The parent's initial Python `urllib` GET and `curl` HEAD attempts were reset. Agent 1 subsequently verified successful GET downloads with a browser User-Agent, and the CLI's live smoke succeeded. The initial failures therefore did not block INMET acceptance testing.
- No application files existed at baseline. The Rust toolchain was present.

## Agent 1: milestones 1–2

Initial implementation delivered and accepted after correction round 1/3. Rounds 2 and 3 were not needed. The prerequisite for agent 2 is satisfied.

### Initial implementation

- Single Rust package with `fetch` and `status`, a versioned SQLite schema, request/HTTP-attempt/manifest ledgers, station metadata, 17 INMET observation mappings, per-series synchronization, revised-value upserts, annual archive retrieval, and serial rate limiting.
- Streamed ZIP imports use temporary SQLite staging; successful observation/provenance/checkpoint/manifest changes commit together, then the archive is deleted.
- Verified source formats: legacy 2000 A001 and a small fixture from the 2025 A001 export. Agent downloaded the 2025 archive for format investigation but did not import it nationwide.
- Current behavior is documented in `docs/inmet-automatic.md`; agent implementation evidence is in `.dev/milestones-1-2.md`.

### Independent checks of the initial implementation

- Parent ran `cargo test --locked`: 7 tests passed at that checkpoint. Agent subsequently reported 8 passing tests and passing formatting/Clippy checks.
- Parent inspected the live smoke database read-only. It contains 97,512 observations across 17 series, including 11,664 NULL values, covering `2000-05-07T00:00:00Z` through `2000-12-31T23:00:00Z`.
- Parent independently parsed all A001 source rows from the downloaded 2000 ZIP and compared all 97,512 normalized values with SQLite: zero mismatches, including missing values and valid zeros.
- Parent ran SQLite integrity and foreign-key checks: `integrity_check = ok`, zero foreign-key violations.
- Repeat requests inserted zero new observations, retained 97,512 identities, and updated import provenance. The source checksum was `c6c600e3a742a539e401f1522aef40fdc2bb0c772818dda5c706052bcc2039af`.

### Correction round 1

Requested real local HTTP-mock coverage for resume/restart/retry/416/validator handling and failed-attempt persistence; strong validator handling; actual decompression and record bounds; rejection of archives with no supported CSVs; actionable publication-lag warnings; tests for per-stream state/date boundaries; and parser checks for extra fields, UTC semantics, and literal source units. The initial implementation is not accepted merely because its happy-path live sample passed.

The same round also requests reconciliation of abandoned requests/attempts after interruption, while protecting active concurrent runs. Parent suggested a standard-library file lock rather than PID guessing or a new dependency.

During review of the new guards, the parent reproduced an escaped-quote boundary bug: a one-byte-at-a-time reader let a 209-byte logical CSV record pass a 16-byte limit. Parent also identified that database symlinks could acquire separate sibling locks. Agent 1 fixed quote-state tracking across reads, added actual per-entry limits, canonicalized lock identities, and added focused regression tests in the same correction round.

### Acceptance after correction round 1

- Parent ran `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets -- -D warnings`, and `cargo test --locked`: all passed; 26 tests, zero failures. HTTP mocks exercise resume/restart, validators, 416, retry bounds, Retry-After, timing, and failed-attempt persistence.
- Parent regenerated the independent oversized-record reproducer from the revised implementation: the 16-byte limit now rejects the oversized record correctly.
- Parent compared all 97,512 values in the fresh `/tmp/inmet-round1-smoke.sqlite` with the original A001 CSV: zero mismatches. Both requests completed, the second inserted zero new identities, SQLite integrity and foreign keys passed, literal pressure source unit `mB` was retained, and no successful `.part` archive remained.
- Parent ran `git diff --check` and rehashed `scratch/history.sqlite`: passed and unchanged.
- Acceptance assumes a single writable CLI run per canonical database, serial provider transfers, and the agreed small live sample. No nationwide historical import or live all-station `latest` run was performed. Verified formats are 2000 and 2025; unrecognized historical formats fail explicitly.

## Agent 2: milestones 3–4

Started only after agent 1 finished and milestones 1–2 passed independent review. Model: `gpt-6-luna`, reasoning: `max`, Ponytail: full. The tested four-product partial implementation passed correction round 1/3. Round 2/3 began the remaining conventional measurement products from the already-retained archive but was interrupted and superseded by the fresh continuation below. Telemetry download verification remains an explicit milestone gap.

### Initial source investigation

- Parent independently confirmed that the conventional CSV download route returns HTTP 401 without the portal's short-lived request token.
- Agent 2 reverified the ordinary public frontend token flow in memory and retrieved station metadata with HTTP 200. No personal API credentials or authenticated fallback were used.
- Early tokenized conventional archive probes timed out; a later direct single-file request succeeded with HTTP 200 and 28,907 bytes. That success supersedes the initial availability blocker. At that investigation checkpoint implementation and acceptance were still pending; the saved-export and live comparisons below supersede that checkpoint.
- Parent highlighted date-only observation semantics, climate hour/parameter separation, consistency variants, and monthly observation summaries as source-inventory requirements for review.

### Telemetry and download restrictions

- Agent 2 retrieved the telemetry catalog with HTTP 200; it reports 6,582 stations, including station `15455300` (Óbidos).
- Frontend inspection established text format `2`, CSV format `3`, ISO timestamp request serialization, and separate generation/download actions. Returned-observation time basis and safe maximum windows remain unknown.
- One serialized one-day generation request returned HTTP 200 with a JSON body that was not parsed. This establishes only an HTTP response; semantic success, failure, or completion is unknown. Generation was not repeated.
- Parent independently confirmed that the telemetry download event is wired through an invisible reCAPTCHA callback. No telemetry download or challenge bypass was attempted.
- Agent 2 subsequently found challenge gating on conventional selected/batch downloads too. Its earlier one-station selected-route probe preceded that discovery, returned HTTP 504, and retrieved no source data. The conventional single-file route is a separate direct UI action. A final bounded 120-second check returned HTTP 200 in 0.84 seconds, `application/octet-stream`, with the full declared 28,907 bytes. A subsequent read raised an error after that length had already arrived. The exploratory process did not preserve the body, so it could not validate the ZIP. Parent directed agent 2 to save and inspect a fresh safe direct GET and continue milestone 3 implementation; the no-repeat constraint still applies to uncertain telemetry generation, not ordinary verified single-file downloads.

### Handling incident

Agent 2 disclosed two accidental tool-output exposures of an embedded signing value from the publicly served frontend while inspecting JavaScript. The second happened during an unsuccessful attempt to redact source snippets. The value is not reproduced in this report. No personal credentials or generated request tokens were involved, according to the agent. No signing value was added to repository files or SQLite. Temporary downloaded frontend files were removed; that does not erase earlier tool output. Parent instructed the agent to stop emitting source snippets and permit only status/size metadata from the final probe.

### Conventional implementation progress

- The successful direct download enabled actual ANA implementation. Agent 2 added `src/ana.rs`, integrated conventional `fetch` dispatch, and extended shared staging to retain each observation's time basis and quality flags.
- The runtime portal helper fetches current frontend signing configuration without embedding it in source. Parent independently verified the header dataflow using Node's bundled Acorn parser with structural metadata output only: `Authorization` and `HidroWeb-Front` carry the same Bearer-prefixed public token; there is no extra `token` header. Authenticated requests disable redirects.
- Parent inspected the retained station `737039` ZIP: rainfall has 111 monthly rows from 1975–1984; climate has 394 monthly rows from 1975–1978, seven parameter codes and eleven parameter/hour combinations. Annual rainfall totals are blank throughout this sample and remain unverified rather than silently interpreted.
- Parent independently compared every value, original numeric text field, and status flag from `/tmp/ana-smoke-complete.sqlite` against the source ZIP: **17,687 matches, zero mismatches**. Rainfall contributes 3,713 observations and climate 13,974; there are 70 series, 1,760 NULL values, and 3,327 valid zeros. Stored time bases are `date_only` and `source_wall_time`; no UTC offset was invented.
- That live database passed integrity and foreign-key checks, recorded a completed request and manifest, retained 70 checkpoints, and had no completed source archive left in its download directory. Parent checked all eight HTTP-attempt start times: minimum spacing was 1.0 seconds.
- Parent read the reference database using `mode=ro&immutable=1` to identify candidate level/discharge station codes. Station `74100000` then yielded a verified 230,276-byte ZIP with real Cotas and Vazoes files, both consistency levels, daily means and instantaneous level readings, multiple source hours, and instrument/method variants.
- Parent found four level-year groups mixing nonzero annual means with zero/blank-status placeholders within the same year/dimensions. Agent 2 preserves annual-field values per source reporting month with aggregation-year metadata, avoiding destructive last-row overwrites into one yearly identity.
- Explicitly excluded products are rating curves and cross-sections. Additional gauging-summary, sediment, and water-quality products are reported as unsupported. Unknown files must fail instead of disappearing silently.
- A parent scan of the then-current 19 repository source/docs/fixture/config files found zero matches for the live runtime signing value and zero literal JWT candidates. It emitted neither the value nor source snippets. A final scan remains due after edits finish.
- Agent 2 initially reported 32 passing tests, before level/discharge fixtures and pagination/recovery corrections. That checkpoint contained 40 passing tests; the fresh continuation now passes 47. The queued review fixes were consolidated as correction round 1/3 before final handoff.

### Correction round 1

The parent consolidated the initial review findings into one correction round: reject short/truncated CSV rows and archives without a supported CSV; name missing/unverified columns; honor Retry-After without shortening waits; recover or clean only owned abandoned source files; preserve catalog station metadata; count invalid-calendar omissions; describe daily source-column patterns accurately; test annual/reporting-month latest refresh and catalog pagination; remove machine-specific probe tests; and document supported products and telemetry limits. The representative checks and independent acceptance below passed. Agent 2 reported 39 tests after the parser/retry/catalog changes and 40 after adding owned interruption cleanup. Parent also caught a Clippy warning in the new metadata test; the agent fixed the type inference within this same round. No additional source/product expansion was requested in this round.

### Correction round 2: remaining conventional measurement products

Parent requested source verification and parsers for ResumoDescarga, Sedimentos, and QualAgua rather than treating unimplemented available files as an unavoidable blocker. The existing retained ZIP contains all three; no additional nationwide or telemetry request is needed. Parent independently counted 524 gauging-summary rows, 87 sediment rows, and 489 water-quality rows. Water quality has 157 columns, including a quoted vector of 147 source status flags.

The source reveals a substantive identity issue: adding measurement number resolves all 60 repeated gauging-summary date/hour keys, but sediment still has one conflicting duplicate and water quality has 11 duplicate keys (10 conflicting). One sediment duplicate changes temperature from blank to zero; water-quality conflicts include different status vectors. Parent directed agent 2 to inspect full source dimensions and official documentation, preserve legitimate variants, and reject/report unresolved ambiguity rather than use arbitrary last-row ordering or invented timestamps. That earlier round was interrupted; the fresh continuation below resolves these source conflicts and completes acceptance for the verified schemas.

## Final validation and limitations

### Independent ANA river comparison

Parent compared the fresh `/tmp/ana-74100000-final.sqlite` against every supported measurement cell in the retained station `74100000` source ZIP. The independent Python checker expands valid calendar days and monthly statistics, preserves consistency/method/hour/daily-mode identities, and retains annual values in their source reporting month. It compared numeric values, NULLs, exact source numeric text, status flags, and time basis:

- Expected and actual: **112,931 observations**, with zero missing identities, zero extra identities, and zero mismatches.
- NULL values: 1,589; valid zeros: 919.
- Source contains 10 nonempty daily fields beyond their calendar month. The importer reports and counts all 10 as rejected instead of inventing dates.
- SQLite integrity: `ok`; foreign-key violations: zero.
- Source ZIP SHA-256: `b277c488deaff23050f9561e75f927041fb6ae63a88b17e5bbbd91faf0747c8b`.

### Incremental and INMET regression

- Fresh ANA river import completed with 3,337 source rows, 112,931 inserts, 1,589 NULLs, and 10 rejected invalid-calendar cells across 45 series/checkpoints (32 variable codes). A subsequent live incremental `--start latest` request completed with zero inserts and 45 boundary updates. Parent reran the full 112,931-observation comparison after the refresh: zero mismatches. No completed ZIP/partial remains in the application's download directory.
- Parent ran `cargo run --locked -- fetch --provider inmet --station-type automatic --stations A001 --mode historical --start 2000-01-01 --end 2000-12-31 --variables all --db /tmp/inmet-final-regression.sqlite`. It completed with 97,512 inserts, 5,736 source rows, and 11,664 NULLs. All values, original numeric strings, source units, and time bases exactly match the independently source-verified round-1 database. Integrity and foreign keys passed.
- Parent's intermediate `cargo test --locked` run passed all 40 tests, with zero ignored tests.

### Earlier round-1 independent checks

Parent reran the final source tree checks after agent 2's handoff:

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
git diff --check
sha256sum scratch/history.sqlite
```

All passed: **40 tests, zero failures, zero ignored tests**. The reference database hash is unchanged from the baseline. The local Markdown check found zero broken links among seven local links in eight files. A memory-only comparison against the current publicly served signing value found no matching content in 21 repository source, fixture, documentation, and configuration files; no literal JWT candidates were found. Neither the signing value nor remote frontend source was emitted by that scan.

The parent also independently checked the official ANA Hidro data dictionary linked from the ANA documentation: it explicitly defines Cota01–31 in cm and Vazao01–31 in m³/s, alongside the annual mean/status fields. The runtime source preamble remains authoritative for exported consistency and method labels.

### Delivered files

- `Cargo.toml`, `Cargo.lock`, `.gitignore`: build/dependencies and local-output exclusions. Added ANA helpers use explicit CP1252 decoding and already-installed cryptographic/base64 dependencies; no browser or general job framework was introduced.
- `src/main.rs`, `src/cli.rs`: fetch/status entry points, explicit provider/type dispatch, request status and partial-failure reporting.
- `src/db.rs`: versioned schema, station/variable/series metadata, attempts/manifests, staged upserts, provenance/checkpoints, canonical run lock, abandoned-work reconciliation.
- `src/inmet.rs`: annual download/resume and 17-variable normalization with verified fixtures and focused recovery tests.
- `src/ana.rs`: public runtime portal-token helper, verified catalog pagination/metadata, serial direct archives, seven CSV parsers, explicit source limits, retry/resource bounds, owned stale-file cleanup, and per-stream latest semantics.
- `tests/fixtures/`: small real INMET and ANA CSV excerpts. Early investigation artifacts were under `/tmp`. All newly generated test and acceptance artifacts now use ignored `runs/`; they are not repository payloads.
- `README.md`, `docs/inmet-automatic.md`, `docs/ana-status.md`: current usage and limits. `.dev/implementation-plan.md` now reflects public-HTTP-only scope and actual milestone status. `AGENTS.md` no longer incorrectly states that no Rust package exists.
- `.dev/milestones-1-2.md`, `.dev/milestones-3-4.md`: agent evidence and source-specific findings. This report records parent review and acceptance.

### Remaining work and practical risks

- **Milestone 3 is implemented for the seven verified conventional products:** rating curves and cross-sections remain excluded by scope. Annual rainfall totals retain source reporting-month context, and newer QA fields without verified units retain explicit `unit_unverified` markers. Coverage beyond the inspected source formats remains unverified.
- **Milestone 4 is incomplete:** telemetry needs a compliant public download path plus verified archive contents, source time basis, supported date windows, and generation/completion/retry semantics. An HTTP 200 with an unparsed JSON body is not evidence of successful generation. No placeholder parser or authenticated fallback was added.
- Nationwide imports, all live catalog pages, all historical INMET format variants, and all ANA stations/parameters were not exercised. INMET formats inspected are 2000 and 2025; ANA source evidence comes from two stations. Unknown schemas/products fail explicitly.
- ANA uses an undocumented frontend interface and may break when the portal changes. Downloads are serial with at least one second between starts; no agency quota is claimed. ANA restarts interrupted station ZIPs and cleans owned failed artifacts; it does not claim byte-range resume. INMET has validator-based resume.
- Only the small representative live runs and tests described here were performed. No personal credentials, browser automation, CAPTCHA solving, authenticated fallback, nationwide import, or telemetry download was used. The two earlier tool-output disclosures are recorded above; the clean repository scan does not erase them.
- The work is left uncommitted for review. The user's restructuring commit and reference database are preserved.


## Fresh agent continuation (2026-10-23)

The user requested a fresh `gpt-6-luna` agent at `max`, Ponytail full, with a maximum of two correction rounds. The new agent confirmed it read and follows the skill. Parent added `/runs/` to `.gitignore` and documented generated-test-artifact placement in `AGENTS.md`; all test helpers now use that directory. Existing unrelated ignore rules and the user's restructuring remain preserved. No commit was made.

### Initial implementation and independent checks

- Fixed sediment linked-discharge timestamps and isolated temperature-ambiguity flags per cell. Added sample timestamp to sediment record identity, preventing collisions when separate samples refer to one discharge measurement.
- Corrected verified water-quality units for Salmonelas/Colifagos, total alkalinity, and detergents. Added meaningful same-timestamp revision/latest/repeat coverage.
- Parent independently compared retained exports against offline generated databases: **74,270 event measurements**, **112,931 level/discharge observations**, and **17,798 rainfall/climate observations**. All **204,999** match, with zero missing/extra identities and zero value/raw/status/time-basis mismatches. Integrity and foreign keys passed.
- Parent migrated a disposable copy of the real version-1 INMET database under `runs/review/`; all **97,512** observations preserve every legacy column exactly, with empty new keys, integrity `ok`, and zero foreign-key violations.

### Correction round 1 of 2

Parent reproduced two edge defects using generated source variants and the offline harness:

1. Changing only the same QA sample's depth formatting from `0,5` to `0,50` inserted a second set of 147 observations instead of updating the originals. The key must use a validated canonical numeric depth, while retaining original depth text in metadata.
2. An event `Hora` value of `unverified 15:00` was accepted and stored as a valid wall time. The time parser must validate the complete verified source forms and reject unknown prefixes.

Both reproductions and generated databases are under ignored `runs/review/`. Both are fixed and independently rechecked. The depth-format revision now produces **zero inserts and 147 updates**, retaining 147 observations. The malformed time is rejected before observations are imported. The rebuilt full-archive databases still match all **204,999** expected observations. A small redundant-guard Clippy warning was fixed within the same round. **Only one correction round was used; round 2 was not needed.**


### Final acceptance of the fresh continuation

Parent independently ran the final tree:

```sh
cargo fmt --all -- --check
cargo clippy --offline --locked --all-targets -- -D warnings
cargo test --offline --locked
git diff --check
sha256sum scratch/history.sqlite
```

All passed: **47 tests, zero failures, zero ignored tests**. The reference database still matches the baseline SHA-256. Parent reran all three source comparators after the identity correction; values, exact source numeric text, source status variants, time basis, linked/sample timestamps, and observation identity all match. Integrity and foreign keys are clean. The real v1 migration preserves all 97,512 legacy observation rows and columns exactly.

All current source test helpers use ignored `runs/`, with no `/tmp` or `temp_dir()` references in `src/`. Permanent small source fixtures remain in `tests/fixtures/`; Cargo build artifacts remain in the already-ignored `target/`. The final local Markdown link check and repository literal-JWT-pattern scan passed; no fresh runtime signing-value retrieval or scan was performed in this continuation. Earlier handling incidents and their limits remain recorded above.

Current implementation evidence is in [ANA completion](ana-completion.md), [ANA source evidence](milestones-3-4.md), and [ANA usage and limits](../docs/ana-status.md). The saved full archives, comparison scripts, reproduction variants, acceptance databases, and disposable migration database are under `runs/`, including `runs/ana-acceptance/` and `runs/review/`.

**Compatibility limit:** experimental v2 QA databases created before canonical numeric depth keys must be rebuilt in a fresh database and re-imported. The application does not silently merge those old raw-spelling keys. Version-1 INMET migration is independently verified.

**Remaining milestone 4 blocker:** the allowed public HidroWeb frontend has no verified compliant telemetry download path or verified archive/completion semantics. The earlier generation response was not parsed; HTTP 200 is not proof of completion. No new generation, challenge workaround, authenticated service, legacy SOAP fallback, or fabricated telemetry parser was added. Milestone 4 remains explicitly incomplete. No nationwide or all-history-format sweep was run. All implementation changes remain uncommitted.
