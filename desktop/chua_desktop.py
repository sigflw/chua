#!/usr/bin/python3
"""Chua desktop window. Acquisition runs in the packaged Rust backend process."""
import json
import os
import subprocess
from datetime import datetime, timezone
from pathlib import Path
from threading import Thread

import gi
gi.require_version("Gtk", "3.0")
gi.require_version("WebKit2", "4.1")
from gi.repository import GLib, Gtk
from viewer import Viewer


HERE = Path(__file__).resolve().parent
GRID = {"ecmwf", "noaa", "imerg", "era5-icechunk", "era5t", "ifs-analysis", "pardig-nrt", "pardig-lr"}
LEVELS = {"era5-icechunk", "era5t", "ifs-analysis"}
DIRECTORIES = {"era5-icechunk", "pardig-nrt", "pardig-lr"}
FILE_OR_FOLDER = {"camels-br", "cabra", "uniplu-br"}
CATALOGS = {"ana-telemetry", "inmet-automatic", "uniplu-br"}
CREDENTIALS = {
    "bndmet": [("INMET_API_KEY", "INMET API key")],
    "imerg": [("EARTHDATA_TOKEN", "Earthdata token")],
    "era5t": [("CDSAPI_KEY", "CDS API key")],
    "ifs-analysis": [("ECMWF_API_EMAIL", "ECMWF account email"), ("ECMWF_API_KEY", "ECMWF API key")],
}
FIELDS = {
    "stations": ("Stations", "Station codes, separated by commas"),
    "variables": ("Variables", "Variable names, separated by commas"),
    "bbox": ("Bounding box", "West, south, east, north in degrees"),
    "cycle": ("UTC cycle / granule start", "YYYY-MM-DDTHH:MM:SSZ"),
    "pressure-levels": ("Pressure levels", "hPa, separated by commas"),
    "source-timezone": ("Source timezone", "For unzoned clock labels, e.g. America/Sao_Paulo"),
    "states": ("States", "State names or abbreviations, separated by commas"),
    "networks": ("Networks", "Network names, separated by commas"),
    "catalog-ids": ("Catalog IDs", "Identifiers, separated by commas"),
    "max-cadence-seconds": ("Maximum cadence", "Seconds"),
}
REGIONAL = {"states", "networks", "catalog-ids", "max-cadence-seconds"}
FILTERS = {
    "ana-telemetry": {"states", "catalog-ids", "max-cadence-seconds"},
    "ana-xml": {"max-cadence-seconds"},
    "inmet-automatic": {"states", "max-cadence-seconds"},
    "bndmet": {"max-cadence-seconds"},
    "uniplu-br": {"states", "networks", "max-cadence-seconds"},
}


def request_args(action, source, collection, fields, reuse, policy, layout, selected=None):
    args = [action, "--source", source, "--downloads", str(collection / "downloads")]
    if action == "catalog":
        args += ["--format", "csv", "--output", str(selected)]
    else:
        args += ["--collection", str(collection), "--on-error", policy]
        if source.startswith("pardig-"):
            args += ["--pardig-layout", layout]
        if action == "import":
            args += ["--file", str(selected)]
    for key, value in fields.items():
        if action == "catalog" and key not in REGIONAL | {"start", "end", "stations"}:
            continue
        if value.strip():
            # Single arguments also preserve negative coordinates and UTC offsets.
            value = ",".join(item.strip() for item in value.split(","))
            args.append(f"--{key}={value}")
    if reuse:
        args.append("--reuse-downloads")
    return args


def combo(items):
    widget = Gtk.ComboBoxText()
    for key, label in items:
        widget.append(key, label)
    widget.set_active(0)
    return widget


def button(label, callback):
    widget = Gtk.Button(label=label)
    widget.connect("clicked", callback)
    return widget


class Window(Gtk.Window):
    def __init__(self, backend, assets):
        super().__init__(title="Chua")
        self.set_default_size(1100, 780)
        self.backend = backend
        sources = json.loads(subprocess.check_output([backend, "sources"], text=True))
        self.collection = None
        self.busy = False
        self.assets = assets
        self.viewer = None
        self.web = None
        self.view_changed = True
        self.connect("delete-event", self.closing)

        header = Gtk.HeaderBar(title="Chua", subtitle="Local climate and hydrology collections")
        header.set_show_close_button(True)
        self.pick = button("Choose collection…", lambda *_: self.choose_collection())
        header.pack_end(self.pick)
        self.set_titlebar(header)
        self.header = header

        self.pages = Gtk.Notebook()
        self.add(self.pages)
        scroll = Gtk.ScrolledWindow()
        scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        self.pages.append_page(scroll, Gtk.Label(label="Acquire data"))
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12, margin=20)
        scroll.add(box)
        self.form = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
        box.pack_start(self.form, False, False, 0)
        grid = Gtk.Grid(column_spacing=16, row_spacing=8)
        self.form.add(grid)
        self.source = combo([(names[0], " / ".join(names)) for names in sources])
        self.row(grid, 0, "Provider route", self.source)
        self.fields = {}
        self.rows = {}
        today = datetime.now(timezone.utc).date().isoformat()
        for i, key in enumerate(("start", "end"), 1):
            entry = Gtk.Entry(text=today)
            self.fields[key] = entry
            self.row(grid, i, key.capitalize() + " date", entry)
        extra = Gtk.Expander(label="Acquisition options")
        advanced = Gtk.Grid(column_spacing=16, row_spacing=8, margin_top=8)
        extra.add(advanced)
        self.form.add(extra)
        for i, (key, (label, hint)) in enumerate(FIELDS.items(), 3):
            entry = Gtk.Entry(placeholder_text=hint)
            self.fields[key] = entry
            self.rows[key] = self.row(advanced if key in REGIONAL else grid, i, label, entry)
        self.reuse = Gtk.CheckButton(label="Reuse retained provider downloads")
        self.policy = combo([("continue", "Continue with other units"), ("stop", "Stop on first failure")])
        self.layout = combo([(k, k.capitalize()) for k in ("auto", "spatial", "timeseries")])
        self.row(advanced, 20, "On error", self.policy)
        self.rows["layout"] = self.row(advanced, 21, "PARDIG layout", self.layout)
        advanced.attach(self.reuse, 1, 22, 1, 1)

        self.secrets = {}
        for i, (key, label) in enumerate(dict(pair for group in CREDENTIALS.values() for pair in group).items()):
            entry = Gtk.Entry(visibility=False, placeholder_text="Optional if already configured on this computer")
            self.secrets[key] = entry
            self.rows[key] = self.row(grid, 20 + i, label, entry)
        actions = Gtk.Box(spacing=8)
        self.form.add(actions)
        download = button("Download", lambda *_: self.start("fetch"))
        download.get_style_context().add_class("suggested-action")
        actions.add(download)
        self.import_data = button("Import file…", lambda *_: self.start("import"))
        actions.add(self.import_data)
        self.import_folder = button("Import folder…", lambda *_: self.start("import", folder=True))
        actions.add(self.import_folder)
        self.catalog = button("Save station catalog…", lambda *_: self.start("catalog"))
        actions.add(self.catalog)
        self.status = Gtk.Label(label="Choose an existing collection or an empty folder for your first download.",
                                xalign=0, selectable=True, wrap=True)
        box.add(self.status)
        self.details = Gtk.TextView(editable=False, cursor_visible=False, wrap_mode=Gtk.WrapMode.WORD_CHAR)
        box.add(self.details)

        self.explore = Gtk.Box()
        self.pages.append_page(self.explore, Gtk.Label(label="Explore collection"))
        self.pages.connect("switch-page", self.switch_page)
        self.source.connect("changed", self.update_fields)
        self.show_all()
        self.update_fields()

    @staticmethod
    def row(grid, index, label, entry):
        caption = Gtk.Label(label=label, xalign=0)
        caption.set_mnemonic_widget(entry)
        entry.set_hexpand(True)
        grid.attach(caption, 0, index, 1, 1)
        grid.attach(entry, 1, index, 1, 1)
        return caption, entry

    def update_fields(self, *_):
        source = self.source.get_active_id()
        shown = {"variables"}
        if source not in GRID:
            shown |= {"stations"} | FILTERS.get(source, set())
        else:
            shown.add("bbox")
        if source in {"imerg", "ecmwf", "noaa"}:
            shown.add("cycle")
        if source in LEVELS:
            shown.add("pressure-levels")
        if source in {"ana-conventional", "ana-telemetry", "ana-xml", "bndmet"}:
            shown.add("source-timezone")
        if source.startswith("pardig-"):
            shown.add("layout")
        shown.update(key for key, _ in CREDENTIALS.get(source, []))
        for key, widgets in self.rows.items():
            for widget in widgets:
                widget.set_visible(key in shown)
        self.import_data.set_visible(source not in DIRECTORIES)
        self.import_folder.set_visible(source in DIRECTORIES | FILE_OR_FOLDER)
        self.catalog.set_visible(source in CATALOGS)

    def switch_page(self, _, page, index):
        if index == 1 and not self.busy:
            self.load_view()

    def create_view(self):
        from gi.repository import WebKit2
        self.viewer = Viewer(self.assets)
        context = WebKit2.WebContext.new_ephemeral()
        # POSIX locales such as C.UTF-8 are not valid language tags for Intl.
        languages = [lang.split(".")[0].split("@")[0].replace("_", "-") for lang in GLib.get_language_names()]
        context.set_preferred_languages([lang for lang in languages if lang not in {"C", "POSIX"}] or ["en"])
        self.web = WebKit2.WebView.new_with_context(context)
        manager = self.web.get_user_content_manager()
        manager.connect("script-message-received::collection", lambda *_: self.choose_collection())
        manager.register_script_message_handler("collection")
        self.web.connect("decide-policy", self.navigation)
        self.explore.pack_start(self.web, True, True, 0)
        self.web.show()

    def navigation(self, _, decision, kind):
        from gi.repository import WebKit2
        if kind == WebKit2.PolicyDecisionType.NAVIGATION_ACTION:
            url = decision.get_navigation_action().get_request().get_uri()
            if url.split("#")[0] != self.viewer.url.split("#")[0]:
                decision.ignore()
                return True
        return False

    def path_dialog(self, title, action, accept):
        dialog = Gtk.FileChooserDialog(title=title, transient_for=self, action=action)
        dialog.add_buttons("Cancel", Gtk.ResponseType.CANCEL, accept, Gtk.ResponseType.OK)
        if self.collection:
            dialog.set_current_folder(str(self.collection))
        if action == Gtk.FileChooserAction.SAVE:
            dialog.set_current_name(self.source.get_active_id() + "-stations.csv")
            dialog.set_do_overwrite_confirmation(True)
        path = dialog.get_filename() if dialog.run() == Gtk.ResponseType.OK else None
        dialog.destroy()
        return Path(path).resolve() if path else None

    def choose_collection(self):
        if self.busy:
            return False
        path = self.path_dialog("Choose a collection or create a folder", Gtk.FileChooserAction.SELECT_FOLDER, "Choose")
        if path is None:
            return False
        try:
            occupied = not (path / "registry.sqlite").is_file() and any(path.iterdir())
        except OSError as error:
            self.status.set_text(str(error))
            self.pages.set_current_page(0)
            return False
        if occupied:
            self.status.set_text("Choose a folder containing registry.sqlite or an empty destination.")
            self.pages.set_current_page(0)
            return False
        self.collection = path
        self.header.set_subtitle(str(path))
        self.status.set_text("Collection selected.")
        self.refresh_view()
        return True

    def refresh_view(self):
        self.view_changed = True
        if self.pages.get_current_page() == 1:
            self.load_view()

    def load_view(self):
        if not self.view_changed:
            return
        if self.web is None:
            self.create_view()
        self.view_changed = False
        root = self.collection if self.collection and (self.collection / "registry.sqlite").is_file() else None
        self.viewer.select(root)
        self.web.load_uri(self.viewer.url)

    def start(self, action, folder=False):
        if self.busy or (self.collection is None and not self.choose_collection()):
            return
        source = self.source.get_active_id()
        selected = None
        if action == "import":
            kind = Gtk.FileChooserAction.SELECT_FOLDER if folder else Gtk.FileChooserAction.OPEN
            selected = self.path_dialog("Import retained provider data", kind, "Import")
        elif action == "catalog":
            selected = self.path_dialog("Save station catalog", Gtk.FileChooserAction.SAVE, "Save")
        if action != "fetch" and selected is None:
            return
        fields = {k: w.get_text() for k, w in self.fields.items() if w.get_visible()}
        if not all(fields.get(key, "").strip() for key in ("start", "end")):
            self.status.set_text("Enter a start and an end date.")
            return
        args = request_args(action, source, self.collection, fields, self.reuse.get_active(),
                            self.policy.get_active_id(), self.layout.get_active_id(), selected)
        env = os.environ.copy()
        for key, widget in self.secrets.items():
            if widget.get_visible() and widget.get_text():
                env[key] = widget.get_text()
        self.busy = True
        self.pick.set_sensitive(False)
        self.form.set_sensitive(False)
        self.pages.get_nth_page(1).set_sensitive(False)
        self.details.get_buffer().set_text("")
        self.status.set_text(f"Working on {source}…")
        Thread(target=self.run_backend, args=(args, env, selected), daemon=True).start()

    def run_backend(self, args, env, selected):
        try:
            if args[0] == "catalog" and not (self.collection / "registry.sqlite").exists():
                init = subprocess.run([self.backend, "init", "--collection", self.collection],
                                      capture_output=True, text=True)
                if init.returncode:
                    raise ValueError(init.stderr.strip())
            workdir = self.collection / "downloads"
            workdir.mkdir(exist_ok=True)
            result = subprocess.run([self.backend, *args], env=env, cwd=workdir, capture_output=True, text=True)
            detail = result.stderr.strip()
            if args[0] == "catalog":
                message = f"Saved station catalog to {selected}" if result.returncode == 0 else "Catalog failed."
            elif result.stdout.strip():
                report = json.loads(result.stdout)
                count = report["files_written"]
                noun = "file" if count == 1 else "files"
                samples = report["samples"]
                unit = "sample" if samples == 1 else "samples"
                message = (f"{samples:,} {unit} · {count:,} NetCDF {noun} written"
                           + (" · Some acquisition units failed." if result.returncode else ""))
                lines = [*report["warnings"], *(f"{i['outcome']}: {i['station'] or ''} {i['message']}"
                                                for i in report["issues"])]
                detail = "\n".join([*lines, detail]).strip()
            else:
                message = "Acquisition failed."
        except (OSError, ValueError, KeyError) as error:
            message, detail = "Backend error.", str(error)
        GLib.idle_add(self.finished, message, detail)

    def finished(self, message, detail):
        self.busy = False
        self.pick.set_sensitive(True)
        self.form.set_sensitive(True)
        self.pages.get_nth_page(1).set_sensitive(True)
        self.status.set_text(message)
        self.details.get_buffer().set_text(detail)
        self.refresh_view()
        return False

    def closing(self, *_):
        if self.busy:
            self.pages.set_current_page(0)
            self.status.set_text("Acquisition is running. You can close Chua when it finishes.")
            return True
        if self.viewer:
            self.viewer.close()
        Gtk.main_quit()
        return False


if __name__ == "__main__":
    GLib.set_application_name("Chua")
    Window(HERE / "chua", HERE / "web")
    Gtk.main()
