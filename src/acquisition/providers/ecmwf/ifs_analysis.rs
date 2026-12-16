//! Authenticated operational IFS analysis retrieval from ECMWF MARS.
use crate::acquisition::{
    Batch, Request,
    common::{
        grib::{self, NativeDescriptor, NativeField},
        http,
    },
};
use crate::store::{Axis, Block, Dataset, TimeBasis};
use anyhow::{Context, Result, ensure};
use reqwest::{
    blocking::Client,
    header::{HeaderValue, LOCATION, RETRY_AFTER},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

// ECMWF parameter IDs and WMO GRIB2 equivalents. Height and level restrictions
// distinguish near-surface fields from identically encoded pressure parameters.
struct Parameter {
    name: &'static str,
    id: u16,
    grib2: &'static str,
    surface: bool,
    height: Option<f64>,
}
impl Parameter {
    fn canonical(&self) -> &'static str {
        super::variable(self.name).expect("canonical IFS analysis variable")
    }
}
const PARAMETERS: &[Parameter] = &[
    Parameter {
        name: "2t",
        id: 167,
        grib2: "0/0/0",
        surface: true,
        height: Some(2.0),
    },
    Parameter {
        name: "2d",
        id: 168,
        grib2: "0/0/6",
        surface: true,
        height: Some(2.0),
    },
    Parameter {
        name: "10u",
        id: 165,
        grib2: "0/2/2",
        surface: true,
        height: Some(10.0),
    },
    Parameter {
        name: "10v",
        id: 166,
        grib2: "0/2/3",
        surface: true,
        height: Some(10.0),
    },
    Parameter {
        name: "sp",
        id: 134,
        grib2: "0/3/0",
        surface: true,
        height: None,
    },
    Parameter {
        name: "msl",
        id: 151,
        grib2: "0/3/0",
        surface: true,
        height: None,
    },
    Parameter {
        name: "tcwv",
        id: 137,
        grib2: "0/1/64",
        surface: true,
        height: None,
    },
    Parameter {
        name: "skt",
        id: 235,
        grib2: "0/0/17",
        surface: true,
        height: None,
    },
    Parameter {
        name: "t",
        id: 130,
        grib2: "0/0/0",
        surface: false,
        height: None,
    },
    Parameter {
        name: "u",
        id: 131,
        grib2: "0/2/2",
        surface: false,
        height: None,
    },
    Parameter {
        name: "v",
        id: 132,
        grib2: "0/2/3",
        surface: false,
        height: None,
    },
    Parameter {
        name: "q",
        id: 133,
        grib2: "0/1/0",
        surface: false,
        height: None,
    },
    Parameter {
        name: "z",
        id: 129,
        grib2: "0/3/4",
        surface: false,
        height: None,
    },
    Parameter {
        name: "r",
        id: 157,
        grib2: "0/1/1",
        surface: false,
        height: None,
    },
    Parameter {
        name: "w",
        id: 135,
        grib2: "0/2/8",
        surface: false,
        height: None,
    },
];
pub(crate) fn validate(request: &Request) -> Result<()> {
    request.reject_source_timezone()?;
    ensure!(
        request.stations.is_empty(),
        "IFS analysis is gridded and does not accept station selections"
    );
    grib::validate_bbox(request.bbox.context("IFS analysis requires bbox")?)?;
    ensure!(
        request.cycle.is_none(),
        "IFS analysis uses the date range; do not supply a forecast cycle"
    );
    request.variables(&PARAMETERS.iter().map(Parameter::canonical).collect::<Vec<_>>())
        .context("IFS analysis supports instantaneous analysis fields; precipitation tp/rain is unavailable as an analysis")
}
fn parameter(field: &NativeField, d: &NativeDescriptor) -> Result<&'static Parameter> {
    PARAMETERS
        .iter()
        .find(|p| {
            let matched = if field.edition == 1 {
                d.parameter == format!("128/{}", p.id)
            } else {
                d.parameter == p.grib2
            };
            let level_matches = if !p.surface {
                d.pressure_hpa.is_some()
            } else if field.edition == 1 {
                match p.name {
                    "msl" => matches!(d.level_type, 1 | 102),
                    "tcwv" => matches!(d.level_type, 1 | 200),
                    _ => d.level_type == 1 || (d.level_type == 105 && p.height == Some(d.level)),
                }
            } else {
                match p.name {
                    "msl" => d.level_type == 101,
                    "tcwv" => {
                        d.level_type == 1
                            && field
                                .sections
                                .get(&4)
                                .is_some_and(|p| p.get(28) == Some(&8))
                    }
                    _ => p
                        .height
                        .map_or(d.level_type == 1, |h| d.level_type == 103 && d.level == h),
                }
            };
            matched && level_matches
        })
        .context("unsupported IFS analysis parameter/level")
}

fn batch(field: NativeField, request: &Request) -> Result<Option<Batch>> {
    let d = field.descriptor()?;
    let mars = d
        .mars
        .as_ref()
        .context("IFS analysis requires ECMWF MARS archive labels")?;
    ensure!(
        mars.class == 1 && mars.kind == 2 && mars.stream == 1025 && mars.expver == "0001",
        "expected operational IFS analysis (class=od,type=an,stream=oper,expver=1)"
    );
    ensure!(
        field.valid == field.cycle && d.statistic == "instantaneous" && d.interval_start.is_none(),
        "expected an instantaneous IFS analysis at its reference time"
    );
    let p = parameter(&field, &d)?;
    if !request.variables.is_empty() && !request.variables.iter().any(|v| v == p.canonical()) {
        return Ok(None);
    }
    if let Some(level) = d.pressure_hpa
        && !request.pressure_levels.is_empty()
        && !request.pressure_levels.iter().any(|v| *v as f64 == level)
    {
        return Ok(None);
    }
    if !request.range.contains(field.valid.date_naive()) {
        return Ok(None);
    }
    let units = field
        .metadata
        .get("GRIB_UNIT")
        .context("GRIB field missing native units")?
        .trim_matches(['[', ']'])
        .to_string();
    ensure!(!units.is_empty(), "GRIB field has unknown native units");
    let level_key = d
        .pressure_hpa
        .map(|v| format!("{v}hPa"))
        .unwrap_or_else(|| format!("sfc-{}-{}", d.level_type, d.level));
    let mut axes = field.axes;
    if let Some(level) = d.pressure_hpa {
        axes.insert(
            0,
            Axis {
                name: "pressure".into(),
                units: "hPa".into(),
                values: vec![level],
            },
        );
    }
    let attributes = BTreeMap::from([
        ("source_variable".into(), p.name.into()),
        ("cadence_seconds".into(), "21600".into()),
        ("level_type".into(), d.level_type.to_string()),
        ("level".into(), d.level.to_string()),
    ]);
    Ok(Some(Batch {
        dataset: Dataset {
            id: format!(
                "ifs-analysis/{}/{}/{}",
                p.canonical(),
                level_key,
                grib::bbox_key(request.bbox.unwrap())
            ),
            provider: "ecmwf".into(),
            product: "ifs-analysis".into(),
            station: None,
            variable: p.canonical().into(),
            units,
            statistic: d.statistic.into(),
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
    grib::visit_native(
        path,
        request.bbox.context("IFS analysis requires bbox")?,
        scratch,
        &mut |field| {
            if let Some(batch) = batch(field, request)? {
                emit(batch)?;
            }
            Ok(())
        },
    )
}
pub(crate) fn import_file(
    request: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(request)?;
    let scratch = std::env::current_dir()?.join("runs/ifs-analysis");
    import_at(request, path, &scratch, emit)?;
    Ok(Vec::new())
}
fn mars_request(request: &Request, surface: bool, date: chrono::NaiveDate) -> Result<Value> {
    let bbox = request.bbox.context("IFS analysis requires bbox")?;
    let parameters = PARAMETERS
        .iter()
        .filter(|p| {
            p.surface == surface
                && (request.variables.is_empty()
                    || request.variables.iter().any(|v| v == p.canonical()))
        })
        .map(|p| format!("{}.128", p.id))
        .collect::<Vec<_>>();
    let mut value = json!({"class":"od","type":"an","stream":"oper","expver":"1",
        "date":date.format("%Y-%m-%d").to_string(),"time":"00/06/12/18","step":"0",
        "levtype":if surface {"sfc"} else {"pl"},"param":parameters.join("/"),
        "grid":"0.1/0.1","area":format!("{}/{}/{}/{}",bbox[3],bbox[0],bbox[1],bbox[2]),"format":"grib"});
    if !surface {
        value["levelist"] = Value::String(if request.pressure_levels.is_empty() {
            "all".into()
        } else {
            request
                .pressure_levels
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join("/")
        });
    }
    Ok(value)
}
pub(crate) fn fetch(
    request: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(request)?;
    let credentials = Credentials::load()?;
    let client = http::client(15, 120, false)?;
    let mut date = request.range.start;
    loop {
        for surface in [true, false] {
            let payload = mars_request(request, surface, date)?;
            if payload["param"] == "" {
                continue;
            }
            let mut file = tempfile::NamedTempFile::new_in(path)?;
            retrieve(&client, &credentials, &payload, file.as_file_mut())?;
            file.flush()?;
            import_at(request, file.path(), path, emit)?;
        }
        if date == request.range.end {
            break;
        }
        date = date.succ_opt().context("date overflow")?;
    }
    Ok(Vec::new())
}
struct Credentials {
    url: String,
    key: HeaderValue,
    email: HeaderValue,
}
impl Credentials {
    fn load() -> Result<Self> {
        let env = |name| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let explicit_config = env("ECMWF_API_RC_FILE");
        if let Some(path) = &explicit_config {
            ensure!(
                Path::new(path).is_file(),
                "ECMWF_API_RC_FILE does not identify a readable configuration file"
            );
        }
        let config_path = explicit_config
            .map(PathBuf::from)
            .or_else(|| env("HOME").map(|p| PathBuf::from(p).join(".ecmwfapirc")));
        let config: Value = if let Some(path) = config_path.filter(|p| p.exists()) {
            serde_json::from_slice(&std::fs::read(path)?)
                .map_err(|_| anyhow::anyhow!("invalid ECMWF API configuration"))?
        } else {
            Value::Null
        };
        let get = |name, key| {
            env(name).or_else(|| config.get(key).and_then(Value::as_str).map(str::to_string))
        };
        let key = get("ECMWF_API_KEY","key").context("set ECMWF_API_KEY and ECMWF_API_EMAIL or configure ~/.ecmwfapirc (MARS authorization required)")?;
        let email = get("ECMWF_API_EMAIL", "email")
            .context("set ECMWF_API_EMAIL or configure ~/.ecmwfapirc")?;
        let url = get("ECMWF_API_URL", "url").unwrap_or_else(|| "https://api.ecmwf.int/v1".into());
        let mut key = HeaderValue::from_str(&key)
            .map_err(|_| anyhow::anyhow!("invalid ECMWF API key header"))?;
        key.set_sensitive(true);
        let mut email = HeaderValue::from_str(&email)
            .map_err(|_| anyhow::anyhow!("invalid ECMWF API email header"))?;
        email.set_sensitive(true);
        Ok(Self { url, key, email })
    }
}
fn api_url(base: &reqwest::Url, value: &str) -> Result<reqwest::Url> {
    let url = base.join(value).context("invalid ECMWF API URL")?;
    ensure!(
        url.origin() == base.origin(),
        "ECMWF API polling URL changed origin"
    );
    Ok(url)
}
fn retrieve(
    client: &Client,
    credentials: &Credentials,
    payload: &Value,
    target: &mut std::fs::File,
) -> Result<()> {
    let base = reqwest::Url::parse(&format!("{}/", credentials.url.trim_end_matches('/')))
        .context("invalid ECMWF_API_URL")?;
    ensure!(
        base.username().is_empty() && base.password().is_none(),
        "ECMWF_API_URL must not contain credentials"
    );
    let mut location = base.join("services/mars/requests")?;
    let mut submit = true;
    let started = Instant::now();
    let result = loop {
        ensure!(
            started.elapsed() < Duration::from_secs(24 * 60 * 60),
            "ECMWF MARS request polling exceeded 24 hours"
        );
        let request = if submit {
            client.post(location.clone()).json(payload)
        } else {
            client.get(location.clone())
        };
        let response = request
            .header("X-ECMWF-KEY", credentials.key.clone())
            .header("From", credentials.email.clone())
            .header("Accept", "application/json")
            .send()
            .map_err(|e| anyhow::anyhow!("ECMWF API transport: {}", e.without_url()))?;
        let status = response.status();
        ensure!(
            status.is_success() || status.as_u16() == 303,
            "ECMWF API returned HTTP {status}"
        );
        let retry = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(5)
            .min(60);
        if let Some(next) = response
            .headers()
            .get(LOCATION)
            .and_then(|h| h.to_str().ok())
        {
            location = api_url(&location, next)?;
        }
        let bytes = http::read_response(response, 4 * 1024 * 1024)?;
        let body: Value = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("ECMWF API returned invalid JSON"))?;
        ensure!(
            body.get("error").is_none(),
            "ECMWF MARS request failed; inspect the request in the provider account"
        );
        if body["status"] == "complete" || status.as_u16() == 303 {
            break body.get("result").cloned().unwrap_or(body);
        }
        ensure!(
            matches!(
                body["status"].as_str(),
                Some("queued" | "active" | "running" | "submitted")
            ),
            "unexpected ECMWF MARS request status"
        );
        ensure!(
            location.path() != base.join("services/mars/requests")?.path(),
            "ECMWF API omitted request polling Location"
        );
        submit = false;
        if retry > 0 {
            std::thread::sleep(Duration::from_secs(retry));
        }
    };
    let href = result["href"]
        .as_str()
        .context("ECMWF MARS result missing download href")?;
    let expected = result["size"]
        .as_u64()
        .context("ECMWF MARS result missing size")?;
    ensure!(expected > 0, "ECMWF MARS returned an empty result");
    let url = base.join(href).context("invalid ECMWF MARS result href")?;
    ensure!(
        matches!(url.scheme(), "https" | "http")
            && url.username().is_empty()
            && url.password().is_none(),
        "invalid ECMWF MARS download URL"
    );
    // Result URLs may use a separate ECMWF download host. Credentials are sent
    // exclusively to the API origin, never to this download request.
    let response = http::send(client.get(url))?;
    let limit = expected
        .checked_add(1)
        .context("invalid ECMWF MARS result size")?;
    let copied = std::io::copy(&mut response.take(limit), target)?;
    ensure!(
        copied == expected,
        "ECMWF MARS download length does not match result size"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acquisition::common::http::test_support::{response, server};
    use crate::acquisition::{DateRange, Source};
    fn request() -> Request {
        let date = "2007-03-23".parse().unwrap();
        let mut request = Request::new(Source::Ecmwf, DateRange::new(date, date).unwrap());
        request.bbox = Some([-1.0, -1.0, 31.0, 61.0]);
        request
    }
    fn scratch() -> tempfile::TempDir {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs/ifs-analysis-tests");
        std::fs::create_dir_all(&path).unwrap();
        tempfile::tempdir_in(path).unwrap()
    }
    fn sample(name: &str) -> Vec<u8> {
        std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/ecmwf/{name}.grib")),
        )
        .unwrap()
    }
    #[test]
    fn mars_requests_separate_surface_pressure_and_request_provider_grid() {
        let mut request = request();
        request.variables = vec!["temperature_air".into()];
        let sfc = mars_request(&request, true, request.range.start).unwrap();
        assert_eq!(sfc["class"], "od");
        assert_eq!(sfc["type"], "an");
        assert_eq!(sfc["param"], "167.128");
        assert_eq!(sfc["grid"], "0.1/0.1");
        assert_eq!(sfc["area"], "61/-1/-1/31");
        assert_eq!(sfc["time"], "00/06/12/18");
        assert!(sfc.get("levelist").is_none());
        let pl = mars_request(&request, false, request.range.start).unwrap();
        assert_eq!(pl["param"], "130.128");
        assert_eq!(pl["levelist"], "all");
        request.pressure_levels = vec![850, 500];
        assert_eq!(
            mars_request(&request, false, request.range.start).unwrap()["levelist"],
            "850/500"
        );
        request.variables = vec!["rain".into()];
        assert!(validate(&request).is_err());
        request.variables.clear();
        request.bbox = None;
        assert!(validate(&request).is_err());
    }
    #[test]
    fn native_grib1_analysis_is_imported_and_forecast_or_reanalysis_rejected() {
        let scratch = scratch();
        let request = request();
        let path = scratch.path().join("input.grib");
        std::fs::write(&path, sample("regular_ll_sfc_grib1")).unwrap();
        let mut batches = Vec::new();
        import_at(&request, &path, scratch.path(), &mut |b| {
            batches.push(b);
            Ok(())
        })
        .unwrap();
        assert_eq!(batches[0].dataset.variable, "temperature_air");
        assert_eq!(batches[0].dataset.units, "K");
        assert_eq!(batches[0].block.times, ["2007-03-23T12:00:00+00:00"]);
        for (offset, value) in [(8 + 42, 9), (8 + 41, 23)] {
            let mut bytes = sample("regular_ll_sfc_grib1");
            bytes[offset] = value;
            std::fs::write(&path, bytes).unwrap();
            assert!(import_at(&request, &path, scratch.path(), &mut |_| Ok(())).is_err());
        }
    }
    #[test]
    fn pressure_levels_are_coordinates_and_selection_is_exact() {
        let scratch = scratch();
        let path = scratch.path().join("pressure.grib");
        let mut bytes = sample("regular_ll_pl_grib1");
        bytes[8 + 8] = 130;
        std::fs::write(&path, bytes).unwrap();
        let mut request = request();
        request.variables = vec!["temperature_air".into()];
        request.pressure_levels = vec![850];
        let mut batches = Vec::new();
        import_at(&request, &path, scratch.path(), &mut |b| {
            batches.push(b);
            Ok(())
        })
        .unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].block.axes[0].name, "pressure");
        assert_eq!(batches[0].block.axes[0].units, "hPa");
        assert_eq!(batches[0].block.axes[0].values, [850.0]);
        request.pressure_levels = vec![500];
        let mut count = 0;
        import_at(&request, &path, scratch.path(), &mut |_| {
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 0);
    }
    fn grib2_analysis() -> Vec<u8> {
        let mut bytes = sample("regular_ll_pl_grib2");
        // ecCodes's template omits MARS labels. Exercise the documented ECMWF
        // local section layout using an explicit operational-analysis label.
        let mut local = vec![0, 0, 0, 17, 2, 0, 1, 0, 1, 0, 2, 4, 1];
        local.extend(b"0001");
        bytes.splice(37..37, local);
        let n = bytes.len() as u64;
        bytes[8..16].copy_from_slice(&n.to_be_bytes());
        bytes
    }
    #[test]
    fn grib2_pressure_analysis_keeps_native_temperature_and_rejects_forecast_label() {
        let scratch = scratch();
        let path = scratch.path().join("pressure2.grib");
        let mut bytes = grib2_analysis();
        std::fs::write(&path, &bytes).unwrap();
        let request = request();
        let mut batches = Vec::new();
        import_at(&request, &path, scratch.path(), &mut |b| {
            batches.push(b);
            Ok(())
        })
        .unwrap();
        assert_eq!(batches[0].dataset.variable, "temperature_air");
        assert_eq!(batches[0].block.axes[0].values, [1000.0]);
        assert!(
            batches[0]
                .block
                .values
                .iter()
                .all(|v| v.is_some_and(|v| (v - 273.15).abs() < 1e-4))
        );
        bytes[37 + 10] = 9;
        std::fs::write(&path, bytes).unwrap();
        assert!(import_at(&request, &path, scratch.path(), &mut |_| Ok(())).is_err());
    }
    #[test]
    fn grib2_surface_pressure_and_column_parameters_follow_ecmwf_levels() {
        let scratch = scratch();
        let path = scratch.path().join("surface2.grib");
        // Parameter layouts follow ecCodes definitions/grib2/paramId.def.
        for (name, category, number, level_type, level, second_type) in [
            ("2t", 0, 0, 103, 2, 255),
            ("sp", 3, 0, 1, 0, 255),
            ("msl", 3, 0, 101, 0, 255),
            ("tcwv", 1, 64, 1, 0, 8),
        ] {
            let mut bytes = grib2_analysis();
            let p = 126;
            bytes[p + 9] = category;
            bytes[p + 10] = number;
            bytes[p + 22] = level_type;
            bytes[p + 23] = 0;
            bytes[p + 24..p + 28].copy_from_slice(&u32::to_be_bytes(level));
            bytes[p + 28] = second_type;
            std::fs::write(&path, bytes).unwrap();
            let mut batches = Vec::new();
            import_at(&request(), &path, scratch.path(), &mut |b| {
                batches.push(b);
                Ok(())
            })
            .unwrap();
            assert_eq!(batches.len(), 1);
            assert_eq!(
                batches[0].dataset.variable,
                super::super::variable(name).unwrap()
            );
            assert_eq!(batches[0].block.axes.len(), 2);
        }
    }
    #[test]
    fn analyses_append_native_frames_to_a_fresh_collection() {
        let scratch = scratch();
        let path = scratch.path().join("analyses.grib");
        let mut bytes = sample("regular_ll_sfc_grib1");
        let mut next = bytes.clone();
        next[8 + 15] = 18;
        bytes.extend(next);
        std::fs::write(&path, bytes).unwrap();
        let mut collection =
            crate::store::Collection::create(scratch.path().join("collection")).unwrap();
        import_at(&request(), &path, scratch.path(), &mut |b| {
            b.store(&mut collection)
        })
        .unwrap();
        let entries = collection.list().unwrap();
        assert_eq!(entries.len(), 1);
        let block = collection
            .read(&entries[0].dataset.id, &crate::store::Selection::default())
            .unwrap();
        assert_eq!(
            block.times,
            ["2007-03-23T12:00:00+00:00", "2007-03-23T18:00:00+00:00"]
        );
        assert!(block.values.iter().all(|v| *v == Some(1.0)));
    }
    #[test]
    fn webapi_submits_polls_and_downloads_exact_result_without_download_credentials() {
        let scratch = scratch();
        let (url, worker) = server(vec![
            response(
                "201 Created",
                &[("Location", "/jobs/1"), ("Retry-After", "0")],
                br#"{"status":"queued"}"#,
            ),
            response(
                "200 OK",
                &[],
                br#"{"status":"complete","result":{"href":"/data.grib","size":4}}"#,
            ),
            response("200 OK", &[], b"GRIB"),
        ]);
        let credentials = Credentials {
            url,
            key: HeaderValue::from_static("test-key"),
            email: HeaderValue::from_static("test@example.invalid"),
        };
        let mut target = std::fs::File::create(scratch.path().join("result.grib")).unwrap();
        retrieve(
            &http::client(2, 5, false).unwrap(),
            &credentials,
            &json!({"type":"an"}),
            &mut target,
        )
        .unwrap();
        let requests = worker.join().unwrap();
        assert!(requests[0][0].starts_with("POST /services/mars/requests "));
        assert!(requests[1][0].starts_with("GET /jobs/1 "));
        assert!(
            requests[0]
                .iter()
                .any(|s| s.eq_ignore_ascii_case("x-ecmwf-key: test-key"))
        );
        assert!(
            !requests[2]
                .iter()
                .any(|s| s.to_lowercase().starts_with("x-ecmwf-key:")
                    || s.to_lowercase().starts_with("from:"))
        );
    }
    #[test]
    fn webapi_rejects_truncated_download_and_cross_origin_polling() {
        let scratch = scratch();
        let (url, worker) = server(vec![
            response(
                "200 OK",
                &[],
                br#"{"status":"complete","result":{"href":"/data.grib","size":8}}"#,
            ),
            response("200 OK", &[], b"GRIB"),
        ]);
        let credentials = Credentials {
            url,
            key: HeaderValue::from_static("test-key"),
            email: HeaderValue::from_static("test@example.invalid"),
        };
        let mut target = std::fs::File::create(scratch.path().join("result.grib")).unwrap();
        assert!(
            retrieve(
                &http::client(2, 5, false).unwrap(),
                &credentials,
                &json!({}),
                &mut target
            )
            .is_err()
        );
        worker.join().unwrap();
        assert_eq!(
            api_url(
                &reqwest::Url::parse("https://api.ecmwf.int/v1/services/mars/requests/").unwrap(),
                "job-1"
            )
            .unwrap()
            .as_str(),
            "https://api.ecmwf.int/v1/services/mars/requests/job-1"
        );
        assert!(
            api_url(
                &reqwest::Url::parse("https://api.ecmwf.int/v1/").unwrap(),
                "https://other.invalid/jobs/1"
            )
            .is_err()
        );
    }
}
