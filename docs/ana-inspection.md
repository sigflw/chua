# Inspect ANA station records

Use `chua import-ana-inspection` to add conventional ANA spot gaugings,
published rating curves and cross-section surveys to a collection. The command
creates the collection when needed. Each import may include one or more tables.

For a retained HidroWeb conventional station ZIP, extract the inspection CSVs
and give their paths to the importer:

```sh
chua import-ana-inspection --collection runs/ana-example --format hidroweb-csv \
  --gaugings runs/74100000/74100000_ResumoDescarga.csv \
  --curves runs/74100000/74100000_CurvaDescarga.csv \
  --surveys runs/74100000/74100000_PerfilTransversal.csv
```

For comma-delimited tables extracted from one Hidro MDB database, use the
separate survey and vertical-point exports from that same database:

```sh
chua import-ana-inspection --collection runs/ana-example --format mdb-csv \
  --gaugings runs/mdb/_ResumoDescarga_.csv \
  --curves runs/mdb/_CurvaDescarga_.csv \
  --surveys runs/mdb/_PerfilTransversal_.csv \
  --points runs/mdb/_PerfilTransversalVert_.csv
```

The MDB export uses ISO calendar dates or datetime values. The HidroWeb CSV
uses semicolons, Brazilian dates and decimal commas. Source hours are wall-clock
times, with any placeholder date kept in the source fields. The HidroWeb survey
format supports the `Vertical` layout verified for station `74100000`. Entries
use pipe separators, with each entry ending in a comma and an integer
elevation in centimetres. The leading distance may use a decimal comma.
MDB reads distance and elevation from separate columns and keeps fractional
values. The [ANA Hidro data dictionary][dictionary] gives distance in metres
and elevation in centimetres.

The importer retains source fields, source format and text station codes. MDB
records use the supplied `RegistroID`. Where HidroWeb omits that field, the
keys use measurement date, number and consistency for gaugings; validity start,
segment number and consistency for curves; and station, survey number and
consistency for surveys. An incomplete identity uses a digest of the source
fields. Distinct source formats remain visible. A matching key updates the
stored record. Identical inputs may be imported again. The command reports
conflicting rows that share the same identity within a file.

The importer preserves point order and repeated distances. Use a complete
point list for each survey ID included in an MDB point import. A later import
replaces that survey's list; omitting the survey ID leaves its previous points
in place. Points may arrive before survey headers. The import report includes
the retained count and IDs of points with no matching header for that format.
Each audit covers points in the whole collection for the imported format.

## Dashboard

Run `chua dashboard --collection runs/ana-example` and open **ANA station
inspection**. If you select a regular ANA series or its station on the map, the
panel follows its station code. An ANA station picker also lists imported
inspection stations when no ANA series is selected. The shared **Start date**
and **End date** include gaugings and surveys at either date boundary and
published curve segments whose validity overlaps the selected days. A blank
curve end means open validity.

- **Spot gaugings** lists date, source clock, stage, discharge, hydraulics and
  instrument codes. View source fields to see the underlying row. The time
  series chart marks spot values on matching ANA level or discharge series
  with source dates or source-clock labels. The labelled timestamps in the
  table retain their original precision.
- **Rating curves** groups segments by source, dates, consistency and available
  publication or revision timestamps. Choose a validity period to overlay
  its type 1 power equations and view the stored coefficients and stage
  bounds. The scatter uses gaugings dated inside the selected validity and
  dashboard window. Each line ends at its published stage bounds and is drawn
  only where the expression is defined. Other equation and table types have
  source rows available for inspection.
- **Cross sections** lists the surveys by source date. Opening one shows its
  profile and the underlying points in source order. The plot connects
  elevations by horizontal distance. Headers remain visible when points are
  absent.

The power overlay uses `Q = A × (H_cm / 100 − H0)^N`. Coefficients remain as
exported. Comparison against spot gaugings supports this convention for the live
HidroWeb export of station `74100000` and the retained MDB export.
The general ANA dictionary lists `CoefH0` in centimetres, so verify the
coefficient convention before interpreting overlays from other origins.
[ANA Hidro data dictionary][dictionary]

## Verified live archive

On 2026-12-16, the HidroWeb conventional station archive for `74100000`
contained `74100000_ResumoDescarga.csv`, `74100000_CurvaDescarga.csv` and
`74100000_PerfilTransversal.csv`. The profile CSV contained the vertical
measurements in its `Vertical` column. The three exports contained 525
gaugings, 28 curve segments and five surveys with 850 vertical points between
them. The station's archive had no separate
vertical CSV. The inspection command reads retained CSVs. The conventional
`fetch` and `import` commands continue to acquire daily rain, stage and
discharge series. [HidroWeb portal](https://www.snirh.gov.br/hidroweb/) ·
[ANA support and limits](ana-status.md)

[dictionary]: https://www.ana.gov.br/arquivos/infohidrologicas/cadastro/OrientacoesParaEnvioDosDadosHidrologicosColetadosDuranteaResolucaoANEEL_396_1998.pdf#page=55
