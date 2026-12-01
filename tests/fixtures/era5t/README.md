# ERA5T decoder fixtures

ERA5T tests reuse the unmodified public ecCodes samples in
[`../ecmwf/`](../ecmwf/README.md). These are generic native GRIB decoder templates,
not authenticated ERA5/ERA5T observations. Tests create class `ea`, stream `oper`,
experiment `0005` / `0001`, pressure parameter, and interval/bitmap variants in
ignored `runs/era5t-tests/`. No generated variants are committed.

HTTP protocol tests use a local mock of the official CDS datastores retrieve API;
no tokens or downloaded operational data are included here.
