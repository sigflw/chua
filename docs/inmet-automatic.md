# INMET automatic annual archives

`inmet-automatic` downloads public annual ZIPs from 2000 onward and parses
station CSVs. A selected station or all stations can be imported. Each of the
17 measurements becomes a distinct station dataset:

| Variable | Unit |
| --- | --- |
| `precipitation` | mm |
| `pressure_surface`, `pressure_surface_max`, `pressure_surface_min` | hPa |
| `radiation_solar_surface_downward` | kJ/m2 |
| `temperature_air`, `temperature_dew_point`, `temperature_air_max`, `temperature_air_min`, `temperature_dew_point_max`, `temperature_dew_point_min` | °C |
| `humidity_relative`, `humidity_relative_max`, `humidity_relative_min` | % |
| `wind_direction` | degree |
| `wind_gust_max`, `wind_speed` | m/s |

The source's measurement statistics and hourly/previous-hour definitions are
retained. The synonymous pressure spellings mB and hPa use the canonical hPa
label with unchanged numeric values; the source unit spelling is an attribute.
Station metadata includes name, coordinates, elevation, region and founding date
when available.

Source UTC hours remain UTC; there is no database timezone. Blank and -9999
measurements become missing values; zero remains zero. Verified legacy
YYYY-MM-DD / HH:MM and modern YYYY/MM/DD / HHMM UTC forms are supported.
Unknown nonempty source columns, duplicate mappings and malformed rows fail.
The parser bounds CSV records and decompression and reads ZIP members without
extracting them. The CLI and `fetch_with_options` retain complete annual ZIPs
under `DOWNLOADS/inmet/`; `--reuse-downloads` opts into reusing them. Station
headers are inspected before decoding observations, so `--states` and explicit
station selections skip unrelated CSVs. INMET automatic stations declare an
hourly cadence. Each selected station CSV is validated before publication;
the default error policy reports a rejected station and continues with others.
The older `fetch` library entry point uses temporary annual downloads and strict,
incremental publication. See [regional acquisition](regional-acquisition.md)
for selection, error handling and reports.

A station may be absent from some annual archives. Selection across a multi-year
fetch is checked across the requested archives; a valid station CSV with no
in-range observations returns no samples. No coverage is recorded for empty
responses. Repeated acquisition replaces returned samples at matching times.
`--start latest` rereads the last stored day for explicitly selected pairs.

INMET conventional BDMEP and additional live INMET APIs are not implemented.
BNDMET is a separate source with its own request and credential requirements.
See [provider commands](providers.md) and [collection APIs](collections.md).
