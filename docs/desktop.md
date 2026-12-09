# Chua Desktop

On Ubuntu, open the **chua-desktop** `.deb` in the system package installer, select **Install**, then launch **Chua** from the applications menu. The package contains the Rust backend and Dioxus explorer. The package manager supplies GTK and WebKitGTK if needed. The current installer targets x86-64 Linux with Debian package management.

1. Select **Choose collection**. Open an existing Chua collection, or select an empty folder for a new one.
2. In **Acquire data**, select the provider route and inclusive source dates. Enter the station codes or map bounds required by that route. For a grid, enter the bounding box as west, south, east, north. For a live NOAA or ECMWF forecast, enter its UTC cycle.
3. Select **Download**. Chua runs the native acquisition API on your computer, shows the sample count and provider issues, and stores the registry and NetCDF data in the chosen folder. Provider downloads and working files use its `downloads/` directory.
4. Select **Explore collection** to see the refreshed inventory. Click a station or grid cell for its time series, or use **Draw rectangle** for an area mean. Monthly and annual coverage percentages appear when the dataset declares a cadence. [Explorer controls and coverage definitions](browser-explorer.md).

The route menu comes from the installed backend's `chua sources` command. It includes all 17 acquisition routes and displays alternate names alongside the canonical route. **Import file** and **Import folder** read retained inputs. **Save station catalog** is available for ANA telemetry, INMET automatic and UNIPLU-BR. The [provider guide](providers.md) lists route requirements, variables, and supported inputs.

For authenticated downloads, enter the provider credential in the form or use the backend's existing environment and credential files. Form credentials live in memory for the session and are passed to the provider process through its environment. PARDIG uses the backend's Google Application Default Credentials fallback. The explorer reads the selected collection over a private, read-only loopback address while the window is open. Provider requests run in the native backend.

## Build the Linux installer

Use the parent Pixi build environment, the [browser build prerequisites](browser-explorer.md#build-and-open-locally), `patchelf`, and `dpkg-deb`. Run the packaging script from the feature checkout.

```sh
desktop/build-deb.sh
```

The installer is written to `runs/desktop/chua-desktop_<version>_<architecture>.deb`. To exercise the desktop on a machine with a display, run `/usr/bin/python3 -B desktop/test_desktop.py` after building. This uses the system GTK 3 and WebKitGTK 4.1 introspection packages, exercises the native route parser and imports station and gridded fixtures into a temporary collection under `runs/`.
