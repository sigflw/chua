# CABra native fixtures

Small unmodified header/row excerpts from the version 5 native files at
https://zenodo.org/records/7612350 (concept DOI 10.5281/zenodo.4070146).

Climate files retain the first four daily rows, discharge files retain the first
36 rows (including published `NaN` values in station 106), and the general/topography
metadata tables retain rows 100, 106, and 658. The complete tiny REF notice for
station 1 represents one of the 20 catchments without published REF data. Native tabs, UTF-8 series headers,
and Windows-1252 general metadata are preserved. Tests create altered edge-case
rows in memory; they do not edit these excerpts.
