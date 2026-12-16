use dioxus::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use wasm_bindgen::prelude::*;

#[path = "../../src/dataset_labels.rs"]
mod dataset_labels;
#[path = "../../src/analysis/declared.rs"]
mod declared;

#[wasm_bindgen(js_namespace = chua)]
extern "C" {
    fn connect(callback: &Closure<dyn FnMut(JsValue)>);
    fn choose();
    fn view(
        visible: JsValue,
        dataset: &str,
        cadence: Option<u32>,
        levels: JsValue,
        time_window: JsValue,
    );
    fn selectFrame(index: usize);
    fn rectangle();
    fn cell();
    fn fit();
}

#[derive(Clone, Deserialize, PartialEq)]
struct Axis {
    name: String,
    units: String,
    values: Vec<f64>,
}
#[derive(Clone, Deserialize, PartialEq)]
struct Dataset {
    id: String,
    provider: String,
    product: String,
    variable: String,
    units: String,
    code: Option<String>,
    name: Option<String>,
    grid_reference: Option<String>,
    time_kind: String,
    timezone_name: Option<String>,
    utc_offset_seconds: Option<i32>,
    gridded: bool,
    first_year: Option<i32>,
    last_year: Option<i32>,
    levels: Vec<Axis>,
    attributes: BTreeMap<String, String>,
}
impl Dataset {
    fn display_label(&self) -> String {
        let (provider, route) = dataset_labels::source(&self.provider, &self.product);
        let variable = self
            .attributes
            .get("source_long_name")
            .map(|name| name.trim_matches('"'))
            .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case("unknown"))
            .unwrap_or(match self.variable.as_str() {
                "flow" => "River discharge",
                "level" => "Water level",
                "rain" | "rain_mm" | "precipitation" => "Precipitation",
                "air_temperature" | "t2m" => "Air temperature",
                _ => &self.variable,
            });
        let spatial = match (&self.code, &self.name) {
            (Some(code), Some(name)) => format!("{code} ({name})"),
            (Some(code), None) => code.clone(),
            _ => self.grid_reference.clone().unwrap_or_else(|| "Grid".into()),
        };
        let mut qualifiers = dataset_labels::qualifiers(&self.product, &self.attributes);
        for axis in self
            .levels
            .iter()
            .filter(|axis| axis.units.eq_ignore_ascii_case("hPa"))
        {
            let levels = if axis.values.len() > 3 {
                format!(
                    "{}–{} hPa ({} levels)",
                    axis.values[0],
                    axis.values[axis.values.len() - 1],
                    axis.values.len()
                )
            } else {
                let values: Vec<_> = axis.values.iter().map(ToString::to_string).collect();
                format!("{} hPa", values.join(", "))
            };
            qualifiers.push(levels);
        }
        let suffix = if qualifiers.is_empty() {
            String::new()
        } else {
            format!(" · {}", qualifiers.join(", "))
        };
        format!("{variable} / {provider} / {route} / {spatial}{suffix}")
    }

    fn cadence(&self) -> Option<u32> {
        declared::seconds(
            &self.provider,
            &self.product,
            self.time_kind == "calendar_date",
            &self.attributes,
        )
    }
    fn clock(&self) -> String {
        match self.time_kind.as_str() {
            "calendar_date" => "Source calendar dates".into(),
            "local_datetime" => self.timezone_name.clone().unwrap_or_else(|| {
                let s = self.utc_offset_seconds.unwrap_or_default();
                let a = s.unsigned_abs();
                format!(
                    "Source clock UTC{}{:02}:{:02}:{:02}",
                    if s < 0 { "−" } else { "+" },
                    a / 3600,
                    a / 60 % 60,
                    a % 60
                )
            }),
            _ => "UTC".into(),
        }
    }
}

#[derive(Default, Clone)]
struct Explorer {
    datasets: Vec<Dataset>,
    provider: String,
    product: String,
    variable: String,
    station: String,
    selected: String,
    year: Option<i32>,
    time_window: TimeWindow,
    levels: BTreeMap<String, usize>,
}
impl Explorer {
    fn visible(&self) -> Vec<&Dataset> {
        let search = self.station.to_lowercase();
        self.datasets
            .iter()
            .filter(|d| {
                (self.provider.is_empty() || d.provider == self.provider)
                    && (self.product.is_empty() || d.product == self.product)
                    && (self.variable.is_empty() || d.variable == self.variable)
                    && (search.trim().is_empty()
                        || d.code.as_ref().is_some_and(|code| {
                            let label = format!("{code} {}", d.name.as_deref().unwrap_or_default())
                                .to_lowercase();
                            search.split_whitespace().all(|s| label.contains(s))
                        }))
            })
            .collect()
    }
    fn active<'a>(&self, visible: &[&'a Dataset]) -> Option<&'a Dataset> {
        visible
            .iter()
            .copied()
            .find(|d| d.id == self.selected)
            .or_else(|| visible.first().copied())
    }
}
#[derive(Clone, Default, Serialize)]
struct TimeWindow {
    start: String,
    end: String,
}
impl TimeWindow {
    fn year(year: i32) -> Self {
        Self {
            start: format!("{year:04}-01-01"),
            end: format!("{year:04}-12-31"),
        }
    }
}
#[derive(Clone, Deserialize, PartialEq)]
struct Count {
    valid: f64,
    expected: u64,
}
#[derive(Clone, Deserialize, PartialEq)]
struct Year {
    year: i32,
    months: Vec<Count>,
    annual: Count,
}
#[derive(Clone, Default, Deserialize, PartialEq)]
struct Analysis {
    years: Vec<Year>,
    samples: usize,
    missing: usize,
    description: String,
}
#[derive(Clone, Deserialize, PartialEq)]
struct Frame {
    index: usize,
    label: String,
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Event {
    Opening,
    Inventory { datasets: Vec<Dataset> },
    Select { id: String },
    Status { message: String, error: bool },
    Result { analysis: Analysis },
    Frame { frame: Frame },
}
fn js(value: &impl Serialize) -> JsValue {
    value
        .serialize(&serde_wasm_bindgen::Serializer::json_compatible())
        .expect("serializable view state")
}

fn main() {
    dioxus::launch(App);
}

#[component]
fn App() -> Element {
    let mut explorer = use_signal(Explorer::default);
    let mut analysis = use_signal(|| None::<Analysis>);
    let mut frame = use_signal(|| None::<Frame>);
    let mut status = use_signal(|| ("Choose a collection folder to begin.".to_string(), false));
    use_effect(move || {
        let listener =
            Closure::new(
                move |value| match serde_wasm_bindgen::from_value::<Event>(value) {
                    Ok(Event::Opening) => {
                        explorer.set(Explorer::default());
                        analysis.set(None);
                        frame.set(None);
                        status.set(("Reading collection…".into(), false));
                    }
                    Ok(Event::Inventory { datasets }) => {
                        let empty = datasets.is_empty();
                        // ANA inspection can use the shared dates before the registry loads.
                        explorer.write().datasets = datasets;
                        status.set((
                            if empty {
                                "This collection contains no datasets."
                            } else {
                                ""
                            }
                            .into(),
                            false,
                        ));
                    }
                    Ok(Event::Select { id }) => {
                        let mut e = explorer.write();
                        e.selected = id;
                        e.levels.clear();
                    }
                    Ok(Event::Status { message, error }) => {
                        analysis.set(None);
                        frame.set(None);
                        status.set((message, error));
                    }
                    Ok(Event::Result { analysis: result }) => {
                        analysis.set(Some(result));
                        status.set((String::new(), false));
                    }
                    Ok(Event::Frame { frame: selection }) => frame.set(Some(selection)),
                    Err(error) => {
                        status.set((format!("Cannot read browser result: {error}"), true))
                    }
                },
            );
        connect(&listener);
        // The page has a single root and one listener for its lifetime.
        listener.forget();
    });
    use_effect(move || {
        let e = explorer.read();
        let visible = e.visible();
        let d = e.active(&visible);
        view(
            js(&visible.iter().map(|d| &d.id).collect::<Vec<_>>()),
            d.map_or("", |d| &d.id),
            d.and_then(Dataset::cadence),
            js(&e.levels),
            js(&e.time_window),
        );
    });

    let e = explorer.read();
    let visible = e.visible();
    let active = e.active(&visible);
    let providers = e
        .datasets
        .iter()
        .map(|d| &d.provider)
        .collect::<BTreeSet<_>>();
    let products = e
        .datasets
        .iter()
        .filter(|d| e.provider.is_empty() || d.provider == e.provider)
        .map(|d| &d.product)
        .collect::<BTreeSet<_>>();
    let variables = e
        .datasets
        .iter()
        .filter(|d| {
            (e.provider.is_empty() || d.provider == e.provider)
                && (e.product.is_empty() || d.product == e.product)
        })
        .map(|d| &d.variable)
        .collect::<BTreeSet<_>>();
    let current = active.map_or("", |d| d.id.as_str());
    let gridded = active.is_some_and(|d| d.gridded);
    let custom =
        e.year.is_none() && (!e.time_window.start.is_empty() || !e.time_window.end.is_empty());
    let (message, is_error) = status.read().clone();
    let data = analysis.read().clone();
    rsx! {
        header { class: "mast",
            span { class: "brand", "Chua" }
            span { class: "app-name", "Collection explorer" }
            button { class: "primary", onclick: move |_| choose(), "Open collection" }
        }
        main { class: "workspace",
            aside {
                h2 { "Collection" }
                label {
                    "Provider"
                    select {
                        value: "{e.provider}",
                        onchange: move |ev| {
                            let mut e = explorer.write();
                            e.provider = ev.value();
                            e.product.clear();
                            e.variable.clear();
                            e.levels.clear();
                        },
                        option { value: "", "All providers" }
                        for v in providers {
                            option { value: "{v}", "{v}" }
                        }
                    }
                }
                label {
                    "Product"
                    select {
                        value: "{e.product}",
                        onchange: move |ev| {
                            let mut e = explorer.write();
                            e.product = ev.value();
                            e.variable.clear();
                            e.levels.clear();
                        },
                        option { value: "", "All products" }
                        for v in products {
                            option { value: "{v}", "{v}" }
                        }
                    }
                }
                label {
                    "Variable"
                    select {
                        value: "{e.variable}",
                        onchange: move |ev| {
                            let mut e = explorer.write();
                            e.variable = ev.value();
                            e.levels.clear();
                        },
                        option { value: "", "All variables" }
                        for v in variables {
                            option { value: "{v}", "{v}" }
                        }
                    }
                }
                label {
                    "Station search"
                    input {
                        r#type: "search",
                        placeholder: "Code or name",
                        value: "{e.station}",
                        oninput: move |ev| {
                            let mut e = explorer.write();
                            e.station = ev.value();
                            e.levels.clear();
                        },
                    }
                }
                label {
                    "Dataset"
                    select {
                        id: "datasets",
                        value: "{current}",
                        onchange: move |ev| {
                            let mut e = explorer.write();
                            e.selected = ev.value();
                            e.levels.clear();
                        },
                        if visible.is_empty() {
                            option { "No datasets" }
                        }
                        for d in &visible {
                            option {
                                value: "{d.id}",
                                {d.display_label()}
                            }
                        }
                    }
                }
                if let Some(d) = active {
                    if let (Some(first), Some(last)) = (d.first_year, d.last_year) {
                        label {
                            "Year"
                            select {
                                value: e.year.map(|y| y.to_string()).unwrap_or_else(|| {
                                    if custom { "custom".into() } else { String::new() }
                                }),
                                onchange: move |ev| {
                                    let mut e = explorer.write();
                                    e.year = ev.value().parse().ok();
                                    e.time_window = e.year.map(TimeWindow::year).unwrap_or_default();
                                },
                                option { value: "", "All years" }
                                if custom {
                                    option { value: "custom", disabled: true, "Custom dates" }
                                }
                                if let Some(year) = e.year.filter(|y| *y < first || *y > last) {
                                    option { value: "{year}", "{year}" }
                                }
                                for y in first..=last {
                                    option { value: "{y}", "{y}" }
                                }
                            }
                        }
                    }
                }
                label {
                    "Start date"
                    input {
                        r#type: "date",
                        value: "{e.time_window.start}",
                        onchange: move |ev| {
                            let mut e = explorer.write();
                            e.year = None;
                            e.time_window.start = ev.value();
                        },
                    }
                }
                label {
                    "End date"
                    input {
                        r#type: "date",
                        value: "{e.time_window.end}",
                        onchange: move |ev| {
                            let mut e = explorer.write();
                            e.year = None;
                            e.time_window.end = ev.value();
                        },
                    }
                }
                if let Some(d) = active {
                    for axis in &d.levels {
                        label {
                            "{axis.name} ({axis.units})"
                            select {
                                value: "{e.levels.get(&axis.name).copied().unwrap_or(0)}",
                                onchange: {
                                    let name = axis.name.clone();
                                    move |ev: FormEvent| {
                                        if let Ok(i) = ev.value().parse() {
                                            explorer.write().levels.insert(name.clone(), i);
                                        }
                                    }
                                },
                                for (i, v) in axis.values.iter().enumerate() {
                                    option { value: "{i}", "{v}" }
                                }
                            }
                        }
                    }
                    dl {
                        if let Some(code) = &d.code {
                            dt { "Station" }
                            dd { "{code} {d.name.as_deref().unwrap_or_default()}" }
                        }
                        dt { "Units" }
                        dd { "{d.units}" }
                        dt { "Time basis" }
                        dd { "{d.clock()}" }
                        dt { "Expected cadence" }
                        dd {
                            if let Some(c) = d.cadence() {
                                "{c} s"
                            } else {
                                "Unknown"
                            }
                        }
                    }
                }
                button { id: "ana-curve-shortcut", r#type: "button", hidden: true, "Inspect rating curves" }
                p {
                    class: if is_error { "message error" } else { "message" },
                    role: "status",
                    "{message}"
                }
            }
            div { class: "views",
                section { class: "card",
                    div { class: "section-head",
                        h2 { "Spatial coverage" }
                        div { class: "actions",
                            if gridded {
                                button { onclick: move |_| cell(), "Select cell" }
                                button { onclick: move |_| rectangle(), "Draw rectangle" }
                            }
                            button { onclick: move |_| fit(), "Fit extent" }
                        }
                    }
                    div { id: "map", aria_label: "Interactive coverage map" }
                    p {
                        class: "map-note",
                        id: "map-note",
                        aria_live: "polite",
                    }
                    if gridded {
                        if let (Some(a), Some(f)) = (&data, frame.read().as_ref()) {
                            div { class: "frame-controls",
                                label { r#for: "frame-index", "Grid frame" }
                                input {
                                    id: "frame-index",
                                    r#type: "range",
                                    min: "0",
                                    max: "{a.samples - 1}",
                                    value: "{f.index}",
                                    aria_valuetext: "{f.label}",
                                    disabled: a.samples == 1,
                                    oninput: move |ev| {
                                        if let Ok(index) = ev.value().parse() {
                                            selectFrame(index);
                                        }
                                    },
                                }
                                output { "for": "frame-index", "{f.label}" }
                            }
                        }
                    }
                    div { id: "frame-detail", aria_live: "polite" }
                    p { id: "frame-readout", class: "map-note" }
                }
                section { class: "card",
                    div { class: "section-head",
                        h2 { "Time series" }
                        if let Some(a) = &data {
                            span { class: "detail",
                                "{a.description} · {a.samples} "
                                if a.samples == 1 {
                                    "sample"
                                } else {
                                    "samples"
                                }
                            }
                            if a.missing > 0 {
                                span { class: "detail", "{a.missing} missing values" }
                            }
                        }
                    }
                    div { id: "chart" }
                    p { id: "readout", class: "map-note", aria_live: "off" }
                    p { id: "gauging-key", class: "map-note", hidden: true, "Orange points mark ANA spot gaugings." }
                }
                section { class: "card",
                    div { class: "section-head",
                        h2 { "Temporal coverage" }
                        span { class: "detail", "Valid / expected slots" }
                    }
                    if let Some(a) = &data {
                        if a.years.is_empty() {
                            p { class: "empty",
                                "Coverage unavailable without a declared cadence and samples."
                            }
                        } else {
                            Heatmap { years: a.years.clone() }
                            div { class: "legend",
                                "0%"
                                span {}
                                "100%"
                            }
                        }
                    } else {
                        p { class: "empty", "Select a dataset to see monthly and annual coverage." }
                    }
                }
                section { id: "ana-inspection", class: "card", hidden: true }
            }
        }
    }
}
#[component]
fn Heatmap(years: Vec<Year>) -> Element {
    rsx! {
        div { class: "table-scroll",
            table {
                thead {
                    tr {
                        th { "Year" }
                        for name in [
                            "Jan",
                            "Feb",
                            "Mar",
                            "Apr",
                            "May",
                            "Jun",
                            "Jul",
                            "Aug",
                            "Sep",
                            "Oct",
                            "Nov",
                            "Dec",
                            "Annual",
                        ]
                        {
                            th { "{name}" }
                        }
                    }
                }
                tbody {
                    for row in years {
                        tr {
                            th { scope: "row", "{row.year}" }
                            for count in row.months.into_iter().chain([row.annual]) {
                                CoverageCell { count }
                            }
                        }
                    }
                }
            }
        }
    }
}
#[component]
fn CoverageCell(count: Count) -> Element {
    if count.expected == 0 {
        return rsx! { td { title: "Outside the date window", "—" } };
    }
    let pct = 100.0 * count.valid / count.expected as f64;
    let shade = pct.clamp(0.0, 100.0);
    let style = format!(
        "background: hsl(170 43% {}%); color: {}",
        95.0 - shade * 0.68,
        if shade > 65.0 { "white" } else { "#12352f" }
    );
    let label = if pct > 0.0 && pct < 0.1 {
        "<0.1%".into()
    } else {
        format!("{pct:.1}%")
    };
    let title = format!(
        "{:.4} valid slot equivalents / {} expected ({pct:.4}%)",
        count.valid, count.expected
    );
    rsx! {
        td {
            style,
            title: "{title}",
            tabindex: "0",
            aria_label: "{title}",
            "{label}"
        }
    }
}
