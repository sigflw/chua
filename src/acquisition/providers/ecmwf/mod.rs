pub mod era5_icechunk;
pub mod era5t;
pub mod ifs;
pub mod ifs_analysis;

// Native array names and GRIB short names are acquisition keys.
const VARIABLES: &[(&str, &str)] = &[
    ("t2m", "temperature_air"),
    ("2t", "temperature_air"),
    ("t", "temperature_air"),
    ("skt", "temperature_surface"),
    ("sst", "temperature_sea_surface"),
    ("mx2t", "temperature_air_max"),
    ("mn2t", "temperature_air_min"),
    ("d2m", "temperature_dew_point"),
    ("2d", "temperature_dew_point"),
    ("tp", "precipitation"),
    ("cp", "precipitation_convective"),
    ("lsp", "precipitation_large_scale"),
    ("mtpr", "precipitation_rate"),
    ("u10", "wind_u"),
    ("10u", "wind_u"),
    ("u", "wind_u"),
    ("v10", "wind_v"),
    ("10v", "wind_v"),
    ("v", "wind_v"),
    ("sp", "pressure_surface"),
    ("msl", "pressure_mean_sea_level"),
    ("z", "geopotential"),
    ("tcwv", "water_vapor_total_column"),
    ("q", "humidity_specific"),
    ("r", "humidity_relative"),
    ("w", "velocity_vertical"),
    ("vo", "vorticity"),
    ("d", "divergence"),
    ("sf", "snowfall"),
    ("sd", "snow_water_equivalent"),
    ("sde", "snow_depth"),
    ("stl1", "temperature_soil_layer_1"),
    ("stl2", "temperature_soil_layer_2"),
    ("stl3", "temperature_soil_layer_3"),
    ("stl4", "temperature_soil_layer_4"),
    ("swvl1", "soil_moisture_layer_1"),
    ("swvl2", "soil_moisture_layer_2"),
    ("swvl3", "soil_moisture_layer_3"),
    ("swvl4", "soil_moisture_layer_4"),
    ("ssrd", "radiation_solar_surface_downward"),
    ("strd", "radiation_thermal_surface_downward"),
    ("ssr", "radiation_solar_surface_net"),
    ("str", "radiation_thermal_surface_net"),
    ("e", "evaporation"),
    ("ro", "runoff"),
    ("tcc", "cloud_cover_total"),
    ("lcc", "cloud_cover_low"),
    ("mcc", "cloud_cover_middle"),
    ("hcc", "cloud_cover_high"),
    ("blh", "boundary_layer_height"),
    ("o3", "ozone_mass_mixing_ratio"),
    ("clwc", "cloud_liquid_water_specific"),
    ("ciwc", "cloud_ice_water_specific"),
    ("cc", "cloud_cover_fraction"),
];

fn variable(native: &str) -> Option<&'static str> {
    VARIABLES
        .iter()
        .find_map(|(key, code)| (*key == native).then_some(*code))
}
