//! Native CDS ERA5/ERA5T retrieval. Archive experiment labels remain distinct.
use crate::acquisition::{
    Batch, Request,
    common::{grib, http},
};
use crate::store::{Axis, Block, Dataset, TimeBasis};
use anyhow::{Context, Result, bail, ensure};
use chrono::{Datelike, NaiveDate};
use reqwest::{Url, blocking::Client, header::HeaderValue};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::Read,
    path::Path,
    time::{Duration, Instant},
};

struct Variable {
    name: &'static str,
    cds: &'static str,
    parameter: u16,
    grib2: &'static str,
    pressure: bool,
}
impl Variable {
    fn canonical(&self) -> &'static str {
        super::variable(self.name).expect("canonical ERA5T variable")
    }
}
macro_rules! variables { ($(($n:literal,$c:literal,$p:literal,$g:literal,$l:literal)),* $(,)?) => { const VARIABLES: &[Variable] = &[$(Variable{name:$n,cds:$c,parameter:$p,grib2:$g,pressure:$l}),*]; }; }
variables![
    ("z", "geopotential", 129, "0/3/4", false),
    ("t2m", "2m_temperature", 167, "0/0/0", false),
    ("d2m", "2m_dewpoint_temperature", 168, "0/0/6", false),
    ("u10", "10m_u_component_of_wind", 165, "0/2/2", false),
    ("v10", "10m_v_component_of_wind", 166, "0/2/3", false),
    ("sp", "surface_pressure", 134, "0/3/0", false),
    ("msl", "mean_sea_level_pressure", 151, "0/3/0", false),
    ("tp", "total_precipitation", 228, "0/1/52|0/1/193", false),
    ("sf", "snowfall", 144, "0/1/53|0/1/198", false),
    ("sd", "snow_depth", 141, "0/1/60|0/1/254", false),
    ("skt", "skin_temperature", 235, "0/0/17", false),
    (
        "stl1",
        "soil_temperature_level_1",
        139,
        "192/128/139",
        false
    ),
    (
        "swvl1",
        "volumetric_soil_water_layer_1",
        39,
        "192/128/39",
        false
    ),
    (
        "ssrd",
        "surface_solar_radiation_downwards",
        169,
        "0/4/7",
        false
    ),
    (
        "strd",
        "surface_thermal_radiation_downwards",
        175,
        "0/5/3",
        false
    ),
    (
        "ssr",
        "surface_net_solar_radiation",
        176,
        "0/4/9|192/180/176",
        false
    ),
    (
        "str",
        "surface_net_thermal_radiation",
        177,
        "0/5/5|192/180/177",
        false
    ),
    ("e", "evaporation", 182, "0/1/199", false),
    ("ro", "runoff", 205, "2/0/33|2/0/201", false),
    ("tcc", "total_cloud_cover", 164, "0/6/1|0/6/192", false),
    ("tcwv", "total_column_water_vapour", 137, "0/1/64", false),
    ("z", "geopotential", 129, "0/3/4", true),
    ("t", "temperature", 130, "0/0/0", true),
    ("u", "u_component_of_wind", 131, "0/2/2", true),
    ("v", "v_component_of_wind", 132, "0/2/3", true),
    ("q", "specific_humidity", 133, "0/1/0", true),
    ("w", "vertical_velocity", 135, "0/2/8", true),
    ("vo", "vorticity", 138, "0/2/12", true),
    ("d", "divergence", 155, "0/2/13", true),
    ("r", "relative_humidity", 157, "0/1/1", true),
    ("o3", "ozone_mass_mixing_ratio", 203, "0/14/1", true),
    (
        "clwc",
        "specific_cloud_liquid_water_content",
        246,
        "0/1/83",
        true
    ),
    (
        "ciwc",
        "specific_cloud_ice_water_content",
        247,
        "0/1/84",
        true
    ),
    ("cc", "fraction_of_cloud_cover", 248, "0/6/32", true),
];
const LEVELS: &[u16] = &[
    1, 2, 3, 5, 7, 10, 20, 30, 50, 70, 100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500,
    550, 600, 650, 700, 750, 775, 800, 825, 850, 875, 900, 925, 950, 975, 1000,
];
pub(crate) fn validate(request: &Request) -> Result<()> {
    request.reject_source_timezone()?;
    grib::validate_bbox(request.bbox.context("ERA5T requires bbox")?)?;
    ensure!(
        request.stations.is_empty(),
        "ERA5T requires bbox, not stations"
    );
    ensure!(
        request.cycle.is_none(),
        "ERA5T does not accept forecast cycle"
    );
    request.variables(
        &VARIABLES
            .iter()
            .map(Variable::canonical)
            .collect::<Vec<_>>(),
    )?;
    ensure!(
        request.pressure_levels.iter().all(|l| LEVELS.contains(l)),
        "unsupported CDS pressure level"
    );
    Ok(())
}

// Exact ecCodes parameter concepts also constrain level bounds and statistics.
// In particular, the same WMO number can represent a rate, an amount, or TOA radiation.
fn matches_native(v: &Variable, edition: u8, d: &grib::NativeDescriptor) -> bool {
    if v.pressure != d.pressure_hpa.is_some() {
        return false;
    }
    let parameter = if edition == 1 {
        d.parameter == format!("128/{}", v.parameter)
    } else {
        v.grib2.split('|').any(|p| p == d.parameter)
    };
    if !parameter {
        return false;
    }
    let amount = matches!(
        v.name,
        "tp" | "sf" | "ssrd" | "strd" | "ssr" | "str" | "e" | "ro"
    );
    if d.statistic
        != if amount {
            "accumulation"
        } else {
            "instantaneous"
        }
    {
        return false;
    }
    if v.pressure {
        return d.second_level_type.is_none();
    }
    if edition == 1 {
        return match v.name {
            "stl1" | "swvl1" => {
                d.level_type == 112
                    && d.second_level_type == Some(112)
                    && d.level == 0.0
                    && d.second_level == Some(7.0)
            }
            "t2m" | "d2m" => d.level_type == 1 || (d.level_type == 105 && d.level == 2.0),
            "u10" | "v10" => d.level_type == 1 || (d.level_type == 105 && d.level == 10.0),
            "msl" => matches!(d.level_type, 1 | 102),
            "tcc" | "tcwv" => matches!(d.level_type, 1 | 200),
            _ => d.level_type == 1,
        };
    }
    match v.name {
        "stl1" | "swvl1" => {
            d.level_type == 106
                && d.second_level_type == Some(106)
                && d.level == 0.0
                && d.second_level
                    .is_some_and(|depth| (depth - 0.07).abs() <= 1e-12)
        }
        "tcc" | "tcwv" => d.level_type == 1 && d.second_level_type == Some(8),
        "t2m" | "d2m" => d.level_type == 103 && d.level == 2.0 && d.second_level_type.is_none(),
        "u10" | "v10" => d.level_type == 103 && d.level == 10.0 && d.second_level_type.is_none(),
        "msl" => d.level_type == 101 && d.second_level_type.is_none(),
        _ => d.level_type == 1 && d.second_level_type.is_none(),
    }
}

fn native_units(v: &Variable, edition: u8, d: &grib::NativeDescriptor) -> &'static str {
    // ecCodes grib2/{units.def,localConcepts/ecmf/units.def}; these labels
    // describe the accepted native statistic, overriding GDAL's static rate tables.
    if edition == 2 {
        match d.parameter.as_str() {
            "0/1/52" | "0/1/53" | "0/1/60" | "2/0/33" => return "kg m**-2",
            "0/6/1" => return "%",
            _ => {}
        }
    }
    match v.name {
        "z" => "m**2 s**-2",
        "t" | "t2m" | "d2m" | "skt" | "stl1" => "K",
        "u" | "v" | "u10" | "v10" => "m s**-1",
        "sp" | "msl" => "Pa",
        "tp" | "ro" => "m",
        "sf" | "sd" | "e" => "m of water equivalent",
        "swvl1" => "m**3 m**-3",
        "ssrd" | "strd" | "ssr" | "str" => "J m**-2",
        "tcc" | "cc" => "(0 - 1)",
        "tcwv" => "kg m**-2",
        "q" | "o3" | "clwc" | "ciwc" => "kg kg**-1",
        "w" => "Pa s**-1",
        "vo" | "d" => "s**-1",
        "r" => "%",
        _ => unreachable!("validated catalog variable"),
    }
}

fn convert(field: grib::NativeField, request: &Request) -> Result<Option<Batch>> {
    let descriptor = field.descriptor()?;
    let mars = descriptor
        .mars
        .as_ref()
        .context("ERA5 requires native ECMWF MARS labels")?;
    ensure!(
        mars.class == 23 && mars.stream == 1025 && [2, 9].contains(&mars.kind),
        "expected deterministic ERA5 operational archive (class ea, stream oper)"
    );
    let product = match mars.expver.trim() {
        "0005" | "5" => "preliminary",
        "0001" | "1" => "final",
        _ => bail!("unsupported ERA5 experiment version"),
    };
    if field.edition == 2
        && matches!(
            descriptor.parameter.as_str(),
            "0/1/193" | "0/1/198" | "0/1/199" | "0/1/254" | "2/0/201" | "0/6/192"
        )
    {
        ensure!(
            field.sections.get(&1).and_then(|p| p.get(10)) == Some(&1),
            "unsupported ECMWF local parameter table version"
        );
    }
    let variable = VARIABLES
        .iter()
        .find(|v| matches_native(v, field.edition, &descriptor));
    let Some(variable) = variable else {
        bail!(
            "unsupported ERA5 native parameter, level bounds or statistic: {}",
            descriptor.parameter
        )
    };
    if !request.variables.is_empty() && !request.variables.iter().any(|v| v == variable.canonical())
    {
        return Ok(None);
    }
    let mut axes = field.axes;
    let level_key = if let Some(level) = descriptor.pressure_hpa {
        ensure!(
            LEVELS.iter().any(|v| f64::from(*v) == level),
            "unsupported ERA5 pressure coordinate"
        );
        if !request.pressure_levels.is_empty()
            && !request
                .pressure_levels
                .iter()
                .any(|v| f64::from(*v) == level)
        {
            return Ok(None);
        }
        axes.insert(
            0,
            Axis {
                name: "pressure".into(),
                units: "hPa".into(),
                values: vec![level],
            },
        );
        format!("pressure={level}")
    } else {
        format!(
            "level={}:{}/second={:?}:{:?}",
            descriptor.level_type,
            descriptor.level,
            descriptor.second_level_type,
            descriptor.second_level
        )
    };
    let units = native_units(variable, field.edition, &descriptor).to_owned();
    let mut attributes = BTreeMap::new();
    attributes.insert("source_variable".into(), variable.name.into());
    attributes.insert("cadence_seconds".into(), "3600".into());
    attributes.insert("expver".into(), mars.expver.clone());
    attributes.insert("kind".into(), mars.kind.to_string());
    let reference_key = if mars.kind == 9 || descriptor.interval_start.is_some() {
        attributes.insert("reference_time".into(), field.cycle.to_rfc3339());
        format!("/reference={}", field.cycle.format("%Y%m%dT%H%M%SZ"))
    } else {
        String::new()
    };
    let interval_key = if let Some(start) = descriptor.interval_start {
        attributes.insert("interval_start".into(), start.to_rfc3339());
        format!("/start={}", start.format("%Y%m%dT%H%M%SZ"))
    } else {
        String::new()
    };
    Ok(Some(Batch {
        dataset: Dataset {
            id: format!(
                "era5t/{product}/kind={}/{}/parameter={}/{level_key}/{}/bbox={}{}{}",
                mars.kind,
                variable.canonical(),
                descriptor.parameter,
                descriptor.statistic,
                grib::bbox_key(request.bbox.unwrap()),
                reference_key,
                interval_key
            ),
            provider: "era5t".into(),
            product: product.into(),
            station: None,
            variable: variable.canonical().into(),
            units,
            statistic: descriptor.statistic.into(),
            time_basis: TimeBasis::OffsetTimestamps,
            attributes,
        },
        block: Block {
            times: vec![field.valid.to_rfc3339()],
            axes,
            values: field.values,
        },
    }))
}
fn import_at(
    request: &Request,
    path: &Path,
    scratch: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<()> {
    grib::visit_native(path, request.bbox.unwrap(), scratch, &mut |field| {
        if let Some(batch) = convert(field, request)? {
            emit(batch)?;
        }
        Ok(())
    })
}
pub(crate) fn import_file(
    request: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(request)?;
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs/era5t-import");
    std::fs::create_dir_all(&base)?;
    let scratch = tempfile::tempdir_in(base)?;
    import_at(request, path, scratch.path(), emit)?;
    Ok(vec![])
}

struct Config {
    endpoint: Url,
    token: HeaderValue,
}
impl Config {
    fn load() -> Result<Self> {
        let config = std::env::var_os("CDSAPI_RC")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| Path::new(&p).join(".cdsapirc")));
        let text = config
            .filter(|p| p.exists())
            .map(std::fs::read_to_string)
            .transpose()
            .context("read CDS configuration")?
            .unwrap_or_default();
        Self::parse(
            std::env::var("CDSAPI_URL").ok(),
            std::env::var("CDSAPI_KEY").ok(),
            &text,
        )
    }
    fn parse(endpoint: Option<String>, token: Option<String>, text: &str) -> Result<Self> {
        let entry = |name| {
            text.lines()
                .filter_map(|s| s.split_once(':'))
                .find(|(k, _)| k.trim() == name)
                .map(|(_, v)| v.trim().to_owned())
        };
        let endpoint = endpoint
            .or_else(|| entry("url"))
            .unwrap_or_else(|| "https://cds.climate.copernicus.eu/api".into());
        let endpoint = Url::parse(&endpoint).map_err(|_| anyhow::anyhow!("invalid CDSAPI_URL"))?;
        ensure!(
            endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.query().is_none()
                && endpoint.fragment().is_none(),
            "CDS endpoint must not contain credentials or query"
        );
        ensure!(
            endpoint.scheme() == "https" || endpoint.host_str() == Some("127.0.0.1"),
            "CDS endpoint requires HTTPS"
        );
        let token = token
            .or_else(|| entry("key"))
            .context("set CDSAPI_KEY or key in CDSAPI_RC / ~/.cdsapirc")?;
        ensure!(
            !token.trim().is_empty() && !token.contains(':'),
            "CDSAPI_KEY must be a personal access token"
        );
        let mut token = HeaderValue::from_str(token.trim())
            .map_err(|_| anyhow::anyhow!("invalid CDSAPI_KEY"))?;
        token.set_sensitive(true);
        Ok(Self { endpoint, token })
    }
    fn url(&self, suffix: &str) -> Result<Url> {
        Url::parse(&format!(
            "{}/{}",
            self.endpoint.as_str().trim_end_matches('/'),
            suffix
        ))
        .context("CDS endpoint")
    }
}
fn json_response(response: reqwest::blocking::Response) -> Result<Value> {
    serde_json::from_slice(&http::read_response(response, 1024 * 1024)?)
        .context("invalid CDS JSON response")
}
fn link(value: &Value, rel: &str, base: &Url) -> Result<Url> {
    let href = value["links"]
        .as_array()
        .and_then(|links| links.iter().find(|v| v["rel"] == rel))
        .and_then(|v| v["href"].as_str())
        .context("CDS response missing link")?;
    base.join(href).context("invalid CDS response link")
}
fn same_origin(url: &Url, config: &Config) -> Result<()> {
    ensure!(
        url.origin() == config.endpoint.origin(),
        "CDS authenticated link changed origin"
    );
    Ok(())
}
fn retrieve(
    client: &Client,
    config: &Config,
    dataset: &str,
    inputs: Value,
    target: &Path,
    poll: Duration,
    deadline: Duration,
) -> Result<()> {
    let url = config.url(&format!("retrieve/v1/processes/{dataset}/execution"))?;
    let submission = json_response(http::send(
        client
            .post(url.clone())
            .header("PRIVATE-TOKEN", config.token.clone())
            .json(&json!({"inputs":inputs})),
    )?)?;
    let monitor = link(&submission, "monitor", &url)?;
    same_origin(&monitor, config)?;
    let start = Instant::now();
    let state = loop {
        ensure!(
            start.elapsed() < deadline,
            "CDS job polling deadline exceeded; job may still exist remotely"
        );
        let state = json_response(http::send(
            client
                .get(monitor.clone())
                .header("PRIVATE-TOKEN", config.token.clone()),
        )?)?;
        match state["status"].as_str() {
            Some("successful") => break state,
            Some("accepted" | "running") => std::thread::sleep(poll),
            Some("failed" | "rejected" | "dismissed" | "deleted") => {
                bail!("CDS job failed; inspect account job status and dataset licence acceptance")
            }
            _ => bail!("unsupported CDS job status"),
        }
    };
    let results = link(&state, "results", &monitor).or_else(|_| {
        Url::parse(&format!(
            "{}/results",
            monitor.as_str().trim_end_matches('/')
        ))
    })?;
    same_origin(&results, config)?;
    let result = json_response(http::send(
        client
            .get(results.clone())
            .header("PRIVATE-TOKEN", config.token.clone()),
    )?)?;
    let asset = &result["asset"]["value"];
    let size = asset["file:size"]
        .as_u64()
        .context("CDS result missing file size")?;
    ensure!(
        (1..=512 * 1024 * 1024).contains(&size),
        "CDS result exceeds 512 MiB download limit; narrow bbox/variables/levels"
    );
    let download = results
        .join(asset["href"].as_str().context("CDS result missing asset")?)
        .context("invalid CDS asset link")?;
    ensure!(
        download.scheme() == "https" || download.host_str() == Some("127.0.0.1"),
        "CDS download requires HTTPS"
    );
    // Signed object-store URLs do not receive the CDS credential.
    let download_client = http::client(10, 120, true)?;
    let response = http::send(download_client.get(download))?;
    let mut file = std::fs::File::create(target)?;
    let copied = std::io::copy(&mut response.take(size + 1), &mut file)
        .context("CDS result transfer failed")?;
    ensure!(copied == size, "CDS download size mismatch");
    Ok(())
}
fn inputs(request: &Request, date: NaiveDate, variable: &Variable) -> Value {
    let bbox = request.bbox.unwrap();
    let mut value = json!({"product_type":["reanalysis"],"variable":[variable.cds],"year":[date.format("%Y").to_string()],"month":[format!("{:02}",date.month())],"day":[format!("{:02}",date.day())],"time":(0..24).map(|h|format!("{h:02}:00")).collect::<Vec<_>>(),"data_format":"grib","download_format":"unarchived","area":[bbox[3],bbox[0],bbox[1],bbox[2]]});
    if variable.pressure {
        value["pressure_level"] = json!(
            if request.pressure_levels.is_empty() {
                LEVELS
            } else {
                &request.pressure_levels
            }
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
        );
    }
    value
}
pub(crate) fn fetch(
    request: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(request)?;
    let config = Config::load()?;
    let client = http::client(10, 120, false)?;
    let mut date = request.range.start;
    loop {
        for variable in VARIABLES.iter().filter(|v| {
            request.variables.is_empty() || request.variables.iter().any(|n| n == v.canonical())
        }) {
            let file = tempfile::NamedTempFile::new_in(path)?;
            retrieve(
                &client,
                &config,
                if variable.pressure {
                    "reanalysis-era5-pressure-levels"
                } else {
                    "reanalysis-era5-single-levels"
                },
                inputs(request, date, variable),
                file.path(),
                Duration::from_secs(10),
                Duration::from_secs(24 * 3600),
            )?;
            import_at(request, file.path(), path, emit)?;
        }
        if date == request.range.end {
            break;
        }
        date = date.succ_opt().context("CDS date overflow")?;
    }
    Ok(vec![])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acquisition::common::http::test_support::{response, server};
    use crate::acquisition::{DateRange, Source};
    fn root() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
    }
    fn scratch() -> tempfile::TempDir {
        let base = root().join("runs/era5t-tests");
        std::fs::create_dir_all(&base).unwrap();
        tempfile::tempdir_in(base).unwrap()
    }
    fn request() -> Request {
        let mut r = Request::new(
            Source::Era5t,
            DateRange::new("2007-03-23".parse().unwrap(), "2007-03-23".parse().unwrap()).unwrap(),
        );
        r.bbox = Some([-1., -1., 31., 61.]);
        r
    }
    fn labelled(edition: u8, pressure: bool, expver: &[u8; 4]) -> Vec<u8> {
        let mut bytes = std::fs::read(root().join(format!(
            "tests/fixtures/ecmwf/regular_ll_{}_grib{edition}.grib",
            if pressure { "pl" } else { "sfc" }
        )))
        .unwrap();
        if edition == 1 {
            bytes[49] = 23;
            bytes[51..53].copy_from_slice(&1025u16.to_be_bytes());
            bytes[53..57].copy_from_slice(expver);
            if pressure {
                bytes[16] = 130;
            }
        } else {
            let mut section = vec![0, 0, 0, 17, 2, 0, 1, 0, 23, 0, 2, 4, 1];
            section.extend(expver);
            if !pressure {
                // The public GRIB2 template is generic surface temperature;
                // ERA5 2m temperature carries an explicit height coordinate.
                bytes[109 + 22] = 103;
                bytes[109 + 23] = 0;
                bytes[109 + 24..109 + 28].copy_from_slice(&2u32.to_be_bytes());
            }
            bytes.splice(37..37, section);
            let size = bytes.len() as u64;
            bytes[8..16].copy_from_slice(&size.to_be_bytes());
        }
        bytes
    }
    fn grib2_case(
        parameter: (u8, u8),
        first: (u8, Option<f64>),
        second: Option<(u8, Option<f64>)>,
        statistic: Option<u8>,
    ) -> Vec<u8> {
        let mut bytes = labelled(2, false, b"0005");
        bytes[26] = 1;
        let mut product = bytes[126..160].to_vec();
        product[9] = parameter.0;
        product[10] = parameter.1;
        let boundary = |product: &mut Vec<u8>, index: usize, (kind, value): (u8, Option<f64>)| {
            product[index] = kind;
            if let Some(value) = value {
                product[index + 1] = 2;
                product[index + 2..index + 6]
                    .copy_from_slice(&((value * 100.0).round() as u32).to_be_bytes());
            } else {
                product[index + 1..index + 6].fill(255);
            }
        };
        boundary(&mut product, 22, first);
        boundary(&mut product, 28, second.unwrap_or((255, None)));
        if let Some(statistic) = statistic {
            product.resize(58, 0);
            product[..4].copy_from_slice(&58u32.to_be_bytes());
            product[8] = 8;
            product[34..36].copy_from_slice(&2007u16.to_be_bytes());
            product[36..41].copy_from_slice(&[3, 23, 13, 0, 0]);
            product[41] = 1;
            product[46] = statistic;
            product[47] = 2;
            product[48] = 1;
            product[49..53].copy_from_slice(&1u32.to_be_bytes());
            product[53] = 1;
        }
        bytes.splice(126..160, product);
        let size = bytes.len() as u64;
        bytes[8..16].copy_from_slice(&size.to_be_bytes());
        bytes
    }
    fn decode_case(bytes: &[u8], scratch: &Path) -> Result<Batch> {
        let file = tempfile::NamedTempFile::new_in(scratch)?;
        std::fs::write(file.path(), bytes)?;
        let mut batches = Vec::new();
        import_at(&request(), file.path(), scratch, &mut |b| {
            batches.push(b);
            Ok(())
        })?;
        ensure!(batches.len() == 1, "expected one test field");
        Ok(batches.remove(0))
    }
    #[test]
    fn amounts_require_native_surface_and_accumulation_and_use_amount_units() {
        let scratch = scratch();
        for (parameter, name, units) in [
            ((1, 52), "tp", "kg m**-2"),
            ((1, 53), "sf", "kg m**-2"),
            ((1, 193), "tp", "m"),
            ((1, 198), "sf", "m of water equivalent"),
            ((1, 199), "e", "m of water equivalent"),
            ((4, 7), "ssrd", "J m**-2"),
            ((5, 3), "strd", "J m**-2"),
            ((4, 9), "ssr", "J m**-2"),
            ((5, 5), "str", "J m**-2"),
            ((180, 176), "ssr", "J m**-2"),
            ((180, 177), "str", "J m**-2"),
            ((0, 33), "ro", "kg m**-2"),
            ((0, 201), "ro", "m"),
        ] {
            let mut valid = grib2_case(parameter, (1, None), None, Some(1));
            if name == "ro" {
                valid[6] = 2;
            } else if parameter.0 == 180 {
                valid[6] = 192;
            }
            let batch = decode_case(&valid, scratch.path()).unwrap();
            assert_eq!(
                batch.dataset.variable,
                super::super::variable(name).unwrap()
            );
            assert_eq!(batch.dataset.units, units);
            assert!(
                batch
                    .block
                    .values
                    .iter()
                    .all(|v| *v == Some(273.1499938964844)),
                "values changed for {name}"
            );
            for statistic in [None, Some(0)] {
                let mut bad = grib2_case(parameter, (1, None), None, statistic);
                if name == "ro" {
                    bad[6] = 2;
                } else if parameter.0 == 180 {
                    bad[6] = 192;
                }
                assert!(
                    decode_case(&bad, scratch.path()).is_err(),
                    "rate accepted as {name}"
                );
            }
            valid[126 + 22] = 8;
            assert!(
                decode_case(&valid, scratch.path()).is_err(),
                "TOA accepted as {name}"
            );
        }
    }
    #[test]
    fn surface_columns_heights_and_snow_units_are_exact() {
        let scratch = scratch();
        for (parameter, name, units) in [
            ((6, 1), "tcc", "%"),
            ((6, 192), "tcc", "(0 - 1)"),
            ((1, 64), "tcwv", "kg m**-2"),
        ] {
            let valid = grib2_case(parameter, (1, None), Some((8, None)), None);
            let batch = decode_case(&valid, scratch.path()).unwrap();
            assert_eq!(
                batch.dataset.variable,
                super::super::variable(name).unwrap()
            );
            assert_eq!(batch.dataset.units, units);
            assert!(
                decode_case(
                    &grib2_case(parameter, (1, None), None, None),
                    scratch.path()
                )
                .is_err()
            );
        }
        for (parameter, name, units) in [
            ((1, 60), "sd", "kg m**-2"),
            ((1, 254), "sd", "m of water equivalent"),
            ((0, 17), "skt", "K"),
            ((3, 4), "z", "m**2 s**-2"),
        ] {
            let batch = decode_case(
                &grib2_case(parameter, (1, None), None, None),
                scratch.path(),
            )
            .unwrap();
            assert_eq!(
                batch.dataset.variable,
                super::super::variable(name).unwrap()
            );
            assert_eq!(batch.dataset.units, units);
            assert!(
                decode_case(
                    &grib2_case(parameter, (8, None), None, None),
                    scratch.path()
                )
                .is_err()
            );
        }
        for (parameter, height) in [((0, 0), 2.0), ((0, 6), 2.0), ((2, 2), 10.0), ((2, 3), 10.0)] {
            assert!(
                decode_case(
                    &grib2_case(parameter, (103, Some(height)), None, None),
                    scratch.path()
                )
                .is_ok()
            );
            assert!(
                decode_case(
                    &grib2_case(parameter, (103, Some(height + 1.0)), None, None),
                    scratch.path()
                )
                .is_err()
            );
        }
    }
    #[test]
    fn soil_layer_one_requires_both_published_boundaries() {
        let scratch = scratch();
        for (parameter, name, units) in [(139, "stl1", "K"), (39, "swvl1", "m**3 m**-3")] {
            let mut grib1 = labelled(1, false, b"0005");
            grib1[16] = parameter;
            grib1[17] = 112;
            grib1[18] = 0;
            grib1[19] = 7;
            let b = decode_case(&grib1, scratch.path()).unwrap();
            assert_eq!(b.dataset.variable, super::super::variable(name).unwrap());
            assert_eq!(b.dataset.units, units);
            grib1[18] = 7;
            grib1[19] = 28;
            assert!(decode_case(&grib1, scratch.path()).is_err());
            let mut grib2 = grib2_case(
                (128, parameter),
                (106, Some(0.0)),
                Some((106, Some(0.07))),
                None,
            );
            grib2[6] = 192;
            let b = decode_case(&grib2, scratch.path()).unwrap();
            assert_eq!(b.dataset.variable, super::super::variable(name).unwrap());
            assert_eq!(b.dataset.units, units);
            for (first, second) in [
                (Some(0.07), Some(0.28)),
                (None, Some(0.07)),
                (Some(0.0), None),
            ] {
                let mut bad = grib2_case((128, parameter), (106, first), Some((106, second)), None);
                bad[6] = 192;
                assert!(
                    decode_case(&bad, scratch.path()).is_err(),
                    "incorrect soil bounds accepted"
                );
            }
        }
    }
    #[test]
    fn forecast_instantaneous_reference_and_kind_prevent_valid_time_collisions() {
        let scratch = scratch();
        let mut collection =
            crate::store::Collection::create(scratch.path().join("forecasts")).unwrap();
        let analysis = labelled(2, false, b"0005");
        let analysis_batch = decode_case(&analysis, scratch.path()).unwrap();
        let mut forecast = analysis.clone();
        forecast[46..48].copy_from_slice(&9u16.to_be_bytes());
        let forecast_batch = decode_case(&forecast, scratch.path()).unwrap();
        forecast[32] = 11;
        forecast[126 + 18..126 + 22].copy_from_slice(&1u32.to_be_bytes());
        let earlier_batch = decode_case(&forecast, scratch.path()).unwrap();
        assert_eq!(analysis_batch.block.times, forecast_batch.block.times);
        assert_eq!(forecast_batch.block.times, earlier_batch.block.times);
        for batch in [&analysis_batch, &forecast_batch, &earlier_batch] {
            batch.store(&mut collection).unwrap();
        }
        assert_eq!(collection.list().unwrap().len(), 3);
        assert_eq!(forecast_batch.dataset.attributes["kind"], "9");
        assert_eq!(
            forecast_batch.dataset.attributes["reference_time"],
            "2007-03-23T12:00:00+00:00"
        );
        assert_eq!(
            earlier_batch.dataset.attributes["reference_time"],
            "2007-03-23T11:00:00+00:00"
        );
    }

    #[test]
    fn native_surface_pressure_variants_and_collection_roundtrip() {
        let scratch = scratch();
        let mut collection =
            crate::store::Collection::create(scratch.path().join("collection")).unwrap();
        for edition in [1, 2] {
            for pressure in [false, true] {
                for expver in [b"0001", b"0005"] {
                    let file = scratch.path().join(format!(
                        "{edition}-{pressure}-{}.grib",
                        std::str::from_utf8(expver).unwrap()
                    ));
                    std::fs::write(&file, labelled(edition, pressure, expver)).unwrap();
                    let mut batches = Vec::new();
                    import_at(&request(), &file, scratch.path(), &mut |b| {
                        batches.push(b);
                        Ok(())
                    })
                    .unwrap();
                    assert_eq!(batches.len(), 1);
                    let b = &batches[0];
                    assert_eq!(
                        b.dataset.product,
                        if expver == b"0005" {
                            "preliminary"
                        } else {
                            "final"
                        }
                    );
                    assert_eq!(b.dataset.units, "K");
                    assert_eq!(b.dataset.variable, "temperature_air");
                    if pressure {
                        assert_eq!(b.block.axes[0].name, "pressure");
                        assert_eq!(
                            b.block.axes[0].values,
                            vec![if edition == 1 { 850. } else { 1000. }]
                        );
                    }
                    let expected = if edition == 1 { 1. } else { 273.1499938964844 };
                    assert!(b.block.values.iter().all(|v| *v == Some(expected)));
                    // Each edition has different published values: use separate collections.
                    if edition == 1 {
                        b.store(&mut collection).unwrap();
                        assert_eq!(
                            collection
                                .read(&b.dataset.id, &crate::store::Selection::default())
                                .unwrap(),
                            b.block
                        );
                    }
                }
            }
        }
        assert_eq!(collection.list().unwrap().len(), 4);
    }
    #[test]
    fn native_accumulation_and_masks_remain_native() {
        let scratch = scratch();
        let mut bytes = labelled(1, false, b"0005");
        bytes[16] = 228;
        bytes[26] = 0;
        bytes[27] = 1;
        bytes[28] = 4;
        bytes[15] |= 64;
        let mut bitmap = vec![0, 0, 68, 0, 0, 0];
        bitmap.extend([255; 62]);
        bitmap[6] = 127;
        bytes.splice(92..92, bitmap);
        let size = bytes.len() as u32;
        bytes[4..7].copy_from_slice(&size.to_be_bytes()[1..]);
        let file = scratch.path().join("rain.grib");
        std::fs::write(&file, bytes).unwrap();
        let mut batches = Vec::new();
        import_at(&request(), &file, scratch.path(), &mut |b| {
            batches.push(b);
            Ok(())
        })
        .unwrap();
        let b = &batches[0];
        assert_eq!(b.dataset.variable, "precipitation");
        assert_eq!(b.dataset.units, "m");
        assert_eq!(b.dataset.statistic, "accumulation");
        assert_eq!(
            b.dataset.attributes["interval_start"],
            "2007-03-23T12:00:00+00:00"
        );
        assert_eq!(b.block.times, ["2007-03-23T13:00:00+00:00"]);
        assert_eq!(b.block.values[0], None);
    }
    #[test]
    fn grib2_accumulation_preserves_interval_and_native_units() {
        let scratch = scratch();
        let mut bytes = labelled(2, false, b"0005");
        bytes[26] = 1; // ECMWF local parameter table version.
        let mut product = bytes[126..160].to_vec();
        product.resize(58, 0);
        product[..4].copy_from_slice(&58u32.to_be_bytes());
        product[8] = 8;
        product[9] = 1;
        product[10] = 193;
        product[22] = 1;
        product[23..28].fill(255);
        product[34..36].copy_from_slice(&2007u16.to_be_bytes());
        product[36..41].copy_from_slice(&[3, 23, 13, 0, 0]);
        product[41] = 1;
        product[46] = 1;
        product[47] = 2;
        product[48] = 1;
        product[49..53].copy_from_slice(&1u32.to_be_bytes());
        product[53] = 1;
        bytes.splice(126..160, product);
        let size = bytes.len() as u64;
        bytes[8..16].copy_from_slice(&size.to_be_bytes());
        let path = scratch.path().join("interval.grib");
        std::fs::write(&path, bytes).unwrap();
        let mut batches = Vec::new();
        import_at(&request(), &path, scratch.path(), &mut |b| {
            batches.push(b);
            Ok(())
        })
        .unwrap();
        assert_eq!(batches[0].dataset.statistic, "accumulation");
        assert_eq!(batches[0].dataset.units, "m");
        let local_id = batches[0].dataset.id.clone();
        let mut standard = std::fs::read(&path).unwrap();
        standard[126 + 10] = 52;
        std::fs::write(&path, standard).unwrap();
        let mut standard_batches = Vec::new();
        import_at(&request(), &path, scratch.path(), &mut |b| {
            standard_batches.push(b);
            Ok(())
        })
        .unwrap();
        assert!(standard_batches[0].dataset.units.contains("kg"));
        assert_ne!(standard_batches[0].dataset.id, local_id);

        assert_eq!(
            batches[0].dataset.attributes["interval_start"],
            "2007-03-23T12:00:00+00:00"
        );
        assert_eq!(batches[0].block.times, ["2007-03-23T13:00:00+00:00"]);
    }

    #[test]
    fn native_grib2_columns_keep_parameter_and_surface_semantics() {
        let scratch = scratch();
        for (category, number, name) in [(1, 64, "tcwv"), (6, 1, "tcc")] {
            let mut bytes = labelled(2, false, b"0005");
            let p = 126;
            bytes[p + 9] = category;
            bytes[p + 10] = number;
            bytes[p + 22] = 1;
            bytes[p + 23..p + 28].fill(255);
            bytes[p + 28] = 8;
            let path = scratch.path().join(format!("{name}.grib"));
            std::fs::write(&path, bytes).unwrap();
            let mut batches = Vec::new();
            import_at(&request(), &path, scratch.path(), &mut |b| {
                batches.push(b);
                Ok(())
            })
            .unwrap();
            assert_eq!(
                batches[0].dataset.variable,
                super::super::variable(name).unwrap()
            );
        }
    }

    #[test]
    fn request_level_selection_and_archive_validation() {
        let scratch = scratch();
        let file = scratch.path().join("pressure.grib");
        std::fs::write(&file, labelled(1, true, b"0005")).unwrap();
        let mut r = request();
        r.pressure_levels = vec![500];
        let mut n = 0;
        import_at(&r, &file, scratch.path(), &mut |_| {
            n += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(n, 0);
        let value = inputs(
            &r,
            r.range.start,
            VARIABLES.iter().find(|v| v.name == "t").unwrap(),
        );
        assert_eq!(value["pressure_level"], json!(["500"]));
        assert_eq!(value["variable"], json!(["temperature"]));
        assert_eq!(value["product_type"], json!(["reanalysis"]));
        assert_eq!(value["data_format"], "grib");
        assert_eq!(value["download_format"], "unarchived");
        assert_eq!(value["year"], json!(["2007"]));
        assert_eq!(value["month"], json!(["03"]));
        assert_eq!(value["day"], json!(["23"]));
        assert_eq!(value["area"], json!([61., -1., -1., 31.]));
        assert_eq!(value["time"].as_array().unwrap().len(), 24);
        r.stations.push("123".into());
        assert!(validate(&r).is_err());
        r.stations.clear();
        r.pressure_levels = vec![999];
        assert!(validate(&r).is_err());
        let source = root().join("tests/fixtures/ecmwf/regular_ll_sfc_grib1.grib");
        assert!(import_at(&request(), &source, scratch.path(), &mut |_| Ok(())).is_err());
    }
    #[test]
    fn credentials_are_sensitive_and_never_echoed() {
        let config = Config::parse(
            None,
            None,
            "url: https://cds.climate.copernicus.eu/api\nkey: test-private-token",
        )
        .unwrap();
        assert!(config.token.is_sensitive());
        assert!(!format!("{:?}", config.token).contains("test-private-token"));
        let error = Config::parse(None, Some("secret\nvalue".into()), "")
            .err()
            .unwrap()
            .to_string();
        assert_eq!(error, "invalid CDSAPI_KEY");
        assert!(Config::parse(None, Some("uid:private".into()), "").is_err());
    }
    #[test]
    fn current_cds_protocol_polls_and_downloads_without_forwarding_credentials() {
        let scratch = scratch();
        let (download, download_worker) = server(vec![response("200 OK", &[], b"GRIB")]);
        let submission = json!({"links":[{"rel":"monitor","href":"/jobs/job-1"}]}).to_string();
        let ready =
            json!({"status":"successful","links":[{"rel":"results","href":"/jobs/job-1/results"}]})
                .to_string();
        let result =
            json!({"asset":{"value":{"href":download,"file:size":4,"type":"application/x-grib"}}})
                .to_string();
        let (url, worker) = server(vec![
            response("201 Created", &[], submission.as_bytes()),
            response("200 OK", &[], br#"{"status":"accepted"}"#),
            response("200 OK", &[], br#"{"status":"running"}"#),
            response("200 OK", &[], ready.as_bytes()),
            response("200 OK", &[], result.as_bytes()),
        ]);
        let config = Config::parse(Some(url), Some("test-private-token".into()), "").unwrap();
        retrieve(
            &http::client(2, 5, false).unwrap(),
            &config,
            "reanalysis-era5-pressure-levels",
            json!({"variable":["temperature"]}),
            &scratch.path().join("result.grib"),
            Duration::ZERO,
            Duration::from_secs(5),
        )
        .unwrap();
        let requests = worker.join().unwrap();
        assert!(
            requests[0][0]
                .contains("POST /retrieve/v1/processes/reanalysis-era5-pressure-levels/execution")
        );
        assert!(
            requests
                .iter()
                .all(|r| r.iter().any(|h| h == "private-token: test-private-token"))
        );
        assert!(
            !download_worker.join().unwrap()[0]
                .iter()
                .any(|h| h.to_lowercase().contains("private-token"))
        );
        assert_eq!(
            std::fs::read(scratch.path().join("result.grib")).unwrap(),
            b"GRIB"
        );
    }
    #[test]
    fn rejected_and_http_errors_do_not_echo_provider_secrets() {
        for status in ["failed", "rejected", "dismissed", "deleted", "unexpected"] {
            let submission = br#"{"links":[{"rel":"monitor","href":"/job"}]}"#;
            let body = json!({"status":status,"message":"test-private-token"}).to_string();
            let (url, worker) = server(vec![
                response("201 Created", &[], submission),
                response("200 OK", &[], body.as_bytes()),
            ]);
            let config = Config::parse(Some(url), Some("test-private-token".into()), "").unwrap();
            let scratch = scratch();
            let err = retrieve(
                &http::client(2, 5, false).unwrap(),
                &config,
                "test",
                json!({}),
                &scratch.path().join("unused"),
                Duration::ZERO,
                Duration::from_secs(5),
            )
            .unwrap_err();
            assert!(!format!("{err:#}").contains("test-private-token"));
            worker.join().unwrap();
        }
        let (url, worker) = server(vec![response("403 Forbidden", &[], b"test-private-token")]);
        let config = Config::parse(Some(url), Some("test-private-token".into()), "").unwrap();
        let scratch = scratch();
        let err = retrieve(
            &http::client(2, 5, false).unwrap(),
            &config,
            "test",
            json!({}),
            &scratch.path().join("unused"),
            Duration::ZERO,
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(!format!("{err:#}").contains("test-private-token"));
        worker.join().unwrap();
    }
}
