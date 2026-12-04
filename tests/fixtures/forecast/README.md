These small synthetic GRIB2 files are copied from `mgb-ops/tests/fixtures/forecast`.
They contain two 2×2 precipitation messages for the 2026-07-20 00 UTC cycle.
ECMWF uses metres and CCSDS packing; NOAA uses kg m^-2 and simple packing.
The changed-grid file exercises rejection of inconsistent message coordinates.
Tests preserve native accumulations rather than converting them into hourly rain.

`noaa-half-degree.grib2` changes only the synthetic NOAA fixture's section-3
last latitude/longitude and i/j increments from 0.25 to 0.5 degrees. Shapes and
packed rainfall values remain unchanged. Independent ecCodes 2.47.0 `grib_ls`
inspection confirmed both 2×2 messages have 0.5-degree increments and last centers
at (0.5, 0.5). SHA-256:
`6987014e95d348bfb3637f61ed2a431671712ab33a5e7b9dd3f16e47aae90dfd`.
It tests physical footprint selection and declared spacing in a one-cell crop.


## Captured NOAA GFS fields

`noaa-20261204-00-f006.grib2` and `noaa-20261204-00-f009.grib2` are unchanged
NOMADS GFS 0.25° surface APCP responses for the 2026-12-04 00 UTC cycle. Each is
406 bytes and contains a 3×3 crop requested with west=-55, south=-30, east=-54.5,
north=-29.5. Capture-completion file times were 08:48:26 and 08:48:49 UTC on
2026-12-04; exact HTTP request/response timing was not logged.

The request endpoint was
`https://nomads.ncep.noaa.gov/cgi-bin/filter_gfs_0p25.pl`, with `file` equal to
`gfs.t00z.pgrb2.0p25.f006` or `gfs.t00z.pgrb2.0p25.f009`,
`dir=/gfs.20261204/00/atmos`, `var_APCP=on`, `lev_surface=on`, `subregion=`,
`leftlon=-55`, `rightlon=-54.5`, `bottomlat=-30`, and `toplat=-29.5`.

- f006 SHA-256: `d2ba65760820169de7def94972ac18c653784dd978fda7c9414c6a303d9bfd53`.
- f009 SHA-256: `c7449c6a80b8ab63ffce16643fdd4a987f6dd2b0dc429dd868bf93b1bfe567be`.

Independent ecCodes 2.47.0 inspection (`grib_ls`, `grib_get_data`) found native
longitudes 305–305.5°, latitudes -30–-29.5°, and valid zero at all nine points.
f006 contains two identical 0–6 h accumulations. f009 contains one 6–9 h rolling
accumulation and one 0–9 h accumulation. These bytes qualify those two retained
fields and their duplicate/rolling handling; they do not establish the complete
3–384 h schedule, nonzero duplicate agreement, or another provider's behavior.
Routine tests use these files without network access or ecCodes.
