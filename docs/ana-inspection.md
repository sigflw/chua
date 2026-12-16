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

Run `chua dashboard --collection runs/ana-example` and open
**ANA detailed discharge inspection** alongside **Data explorer**.
The ANA station picker starts with the selected
explorer station when it has inspection records. Use the picker and optional
inspection dates to filter gaugings and surveys within this tab. Both date
boundaries are inclusive. A blank curve end means open validity.

- **Spot gaugings** lists date, source clock, stage, discharge, hydraulics and
  instrument codes. View source fields to see the underlying row. The time
  series chart marks spot values on matching ANA level or discharge series
  with source dates or source-clock labels. The labelled timestamps in the
  table retain their original precision.
- **Rating Curves** groups segments by source, validity, consistency and
  available publication or revision timestamps. **All available dates** keeps
  historical curves and measurements accessible while the inspection dates
  are narrowed. Choose **Inspection date window** to use those dates.
  The selector lists each validity period once. If several published versions
  share a period, they appear separately in the plot and details. As in
  `rating_curve_explorer`, Plotly puts discharge on the horizontal axis and
  stage on the vertical axis, colors periods, and distinguishes segments
  with marker shapes and line styles. Click a legend entry to toggle a curve
  segment or a set of gaugings and its residuals. The toolbar controls pan
  and zoom.
  Residual panels show `100 × (rated − observed) / observed` against stage and
  date for positive observed discharge. **Measurements and residuals** lists
  the observations, matched segment and calculated values. Type 1 power
  equations are evaluated within their published stage bounds. Other
  equation and table types remain available as source rows.
  [Plotly documentation](https://plotly.com/javascript/)
- **Cross sections** overlays selected surveys on a common distance and
  elevation plot. Filter by a published rating-curve period or use all survey
  dates within the inspection window. With a period selected, the chart can
  show segment upper stages and measured gauging stages at the plot midpoint.
  Survey distances are measured from local origins. Profiles can extend onto
  the floodplain. [ANA survey guidelines](https://www.gov.br/ana/pt-br/assuntos/monitoramento-e-eventos-criticos/monitoramento-hidrologico/monitoramento-hidrologico-do-setor-eletrico/resolucao-conjunta-ana-aneel-127-2022/DiretrizesparaElaboracaodoRelatoriodeInstalcaodeEstacoesHidrologicas.pdf#page=64)
  Bank alignment finds the first crossing of a shared elevation on each side
  of the lowest point and places their midpoint at zero. The automatic
  reference is 90% of the way up the shared two-sided elevation range. Enter a
  reference elevation to adjust the estimate. Profiles that lack two crossings
  use their lowest points. Choose **Lowest point** to use that alignment for all
  profiles. Apply per-survey offsets after alignment. Profile widths and
  elevations stay in the source reference. Hover over a point to see
  both distances, or expand a survey below the plot for its source format,
  header, point count and original distances in source order.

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
