# ANA inspection fixtures

The curve rows for segments `01/03` and `02/03`, survey headers and the first,
second and fourth points of survey `2084` come from MDB-derived ANA exports for
station `74100000`. The fixtures retain a subset of the source columns.

The open-ended polynomial, repeated-distance point and orphan point are
synthetic. Survey `2085` uses a synthetic source clock with fractional seconds
and omits its verticals. `hidroweb-surveys.csv` uses a short excerpt of the live
packed format and a synthetic row with signed distances and integer elevations.
The spot gauging fixture is
[ana-74100000-resumodescarga.csv](../ana-74100000-resumodescarga.csv).
