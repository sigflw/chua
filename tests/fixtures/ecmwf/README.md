# ECMWF GRIB samples

The four `regular_ll_*` files are unmodified ecCodes sample templates downloaded
from https://github.com/ecmwf/eccodes/tree/develop/samples on 2026-12-01.
They are small native GRIB1/GRIB2 surface and pressure-level decoder fixtures,
not observations or proof of access to the operational archive. Tests create
altered bitmap, grid, and archive-label cases only under ignored `runs/`.

The raw ECMWF MARS labels are decoded according to ecCodes
`definitions/grib1/mars_labeling.def` and `definitions/grib2/mars_labeling.def`.
