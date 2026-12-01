These small synthetic GRIB2 files are copied from `mgb-ops/tests/fixtures/forecast`.
They contain two 2×2 precipitation messages for the 2026-07-20 00 UTC cycle.
ECMWF uses metres and CCSDS packing; NOAA uses kg m^-2 and simple packing.
The changed-grid file exercises rejection of inconsistent message coordinates.
Tests preserve native accumulations rather than converting them into hourly rain.
