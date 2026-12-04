# Temporal normalization

Implement the approved on-demand Rust API and `normalize` CLI on top of the
shared bulk acquisition handler. Acquisition continues to publish native data.

Scope: fixed-step sum/mean, rate integration and cumulative deaccumulation for
station series and grids; timezone-aware interval-end results; available
contributions for partial bins; streaming reads with state across artifacts.
Native collections, QC and model workflows remain outside this change.

Implementation is complete. Current API and CLI behavior are documented in
`docs/time.md`. Validation passed: formatting, Clippy with warnings denied, the
full locked test suite and the locked build. The 27 temporal tests cover numeric
and boundary fixtures, streaming across artifacts, partial acquisition and CLI
publication behavior.

A read-only regional check integrated one saved RS–SC PARDIG hour into mm and
matched all 7,254 cells against native frames (maximum absolute error
4.45e-16 mm). Generated outputs and logs remain under
`runs/temporal-normalization/`. Live acquisition and the full regional two-year
normalization were not repeated; this change does not wire normalization into
MGB Ops.
