# ANA support and limits

Implemented sources are `ana-conventional` (HidroWeb CSV), `ana-telemetry`
(HidroWeb JSON) and `ana-xml` (telemetry web service XML). They supply `precipitation`,
`water_level` and `discharge` in mm, cm and m3/s.

Conventional imports read daily fields from Chuvas, Cotas and Vazoes. Provider
consistency level, measurement type/method, daily mode and source hour separate
datasets with different meanings. Rain dates remain dates; source hours remain
wall-clock labels. Daily acquisition skips other recognized products with a warning.
`chua import-ana-inspection` can import retained gaugings, published rating
segments and cross-section surveys and points. See the formats and live
archive verification in [ANA station inspection](ana-inspection.md).

Telemetry JSON maps public station codes to the catalog's internal IDs and
validates returned station identity. Values and timestamps are retained as
published, including null and zero. Its cadence/statistic is `as_published`.
Quality-field presence is validated; per-sample quality flags are not stored.
XML values likewise retain their source times and precision without the hourly
aggregation or integer-level rounding performed downstream in `mgb-ops`.

Conventional consistency levels are source data categories, not locally curated
versions. The application has no local override or preferred-version mechanism.
Different acquisition routes have distinct dataset identities and are not
silently combined. Repeated requests replace current values at matching source
timestamps; no coverage or revision history is kept.

The public HidroWeb frontend is undocumented and can change. Retained fixtures
test known formats, not historical completeness or nationwide availability.
See [provider commands](providers.md) and [collection semantics](collections.md).
