# Regional bulk acquisition

Implement the approved native acquisition workflow without changing schema 3,
dataset identities, source time/value semantics, the RS/SC run, or the reference
database. Current behavior belongs in docs only after implementation.

Implementation is complete. The working interface and regional recipe are in
`docs/regional-acquisition.md`. Validation uses focused fixtures, native CLI
imports, and separate live HidroWeb, INMET and PARDIG requests under
`runs/lib-improvements/`. The full UNIPLU release and regional RS/SC acquisition
were not repeated.

- Public acquisition options, discovery, filters, per-work-unit outcomes.
- HidroWeb multi-station exports, bounded retries/splitting, explicit catalog IDs.
- INMET/UNIPLU state and cadence selection; retained, opt-in reusable inputs.
- Whole-work-unit validation and cross-batch duplicate conflict detection.
- PARDIG historical layout planning, chunk-wise reads and bounded native staging.
- Durable batched append and bounded coalescing; no sync interception.
- Coverage, integrity checks, NetCDF file discovery, CLI commands and examples.
- Focused precision/filter/failure/IO tests plus a small separate live run.

Default new workflow: report station failures and continue, then return nonzero
CLI status. No automatic fallback or ambiguous catalog resolution. Legacy
acquisition entry points retain strict behavior. Validation artifacts go under
`runs/lib-improvements/`; existing acquisition runs are read-only inputs.
