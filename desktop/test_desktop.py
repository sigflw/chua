"""Integration tests. Run with a display and a built Chua backend and explorer."""
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

ROOT = Path(__file__).resolve().parents[1]
APP = Path(os.environ.get("CHUA_TEST_APP", ROOT / "desktop"))
BACKEND = APP / "chua" if (APP / "chua").exists() else ROOT / "target/release/chua"
ASSETS = APP / "web" if (APP / "web").exists() else ROOT / "web/dist"
sys.path.insert(0, str(APP))
from chua_desktop import GLib, Window, request_args
from viewer import Viewer


def until(predicate, seconds=45):
    deadline = time.monotonic() + seconds
    context = GLib.MainContext.default()
    while time.monotonic() < deadline:
        while context.pending():
            context.iteration(False)
        result = predicate()
        if result:
            return result
        time.sleep(.025)
    raise AssertionError("Desktop timed out waiting for " + predicate.__name__)


def evaluate(web, js):
    result = []
    def callback(view, job):
        try:
            result.append(view.evaluate_javascript_finish(job).to_string())
        except GLib.Error as error:
            result.append(str(error))
    web.evaluate_javascript(js, -1, None, None, None, callback)
    until(lambda: result)
    return result[0]


class DesktopTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(dir=ROOT / "runs")
        self.addCleanup(self.tmp.cleanup)
        self.collection = Path(self.tmp.name)

    def test_collection_files(self):
        viewer = Viewer(ASSETS)
        self.addCleanup(viewer.close)
        viewer.select(self.collection)
        base = viewer.url.split("index.html")[0]
        data = self.collection / "data"
        data.mkdir()
        (data / "sample.nc").write_bytes(b"sample")
        url = base + "collection/data/sample.nc"
        with urlopen(Request(url, headers={"Range": "bytes=1-3"})) as response:
            self.assertEqual((response.status, response.read()), (206, b"amp"))
        with urlopen(Request(url, method="HEAD")) as response:
            self.assertEqual(response.headers["Content-Length"], "6")
        for forbidden in ("collection/../registry.sqlite", "collection/data/../../Cargo.toml", "collection/downloads/key"):
            with self.assertRaises(HTTPError) as error:
                urlopen(base + forbidden)
            error.exception.close()
        viewer.select(None)
        with self.assertRaises(HTTPError) as error:
            urlopen(url)
        error.exception.close()

    def test_native_window(self):
        window = Window(BACKEND, ASSETS)
        self.addCleanup(window.destroy)
        self.addCleanup(lambda: window.viewer and window.viewer.close())
        self.assertIsNone(window.web)
        routes = json.loads(subprocess.check_output([BACKEND, "sources"]))
        self.assertEqual(len(routes), 17)
        self.assertEqual(sum(map(len, routes)), 19)
        for route, *aliases in routes:
            self.assertTrue(window.source.set_active_id(route))
            for name in [route, *aliases]:
                for action in ["fetch", "import"]:
                    # Parse each GUI request through the actual binary, stopping at
                    # date validation before network or provider credentials.
                    args = request_args(action, name, self.collection,
                                        {"start": "invalid", "end": "2025-01-01"},
                                        False, "continue", "auto", "fixture")
                    result = subprocess.run([BACKEND, *args], capture_output=True, text=True)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("input contains invalid characters", result.stderr)
        window.source.set_active_id("inmet-automatic")
        for key in ("start", "end"):
            window.fields[key].set_text("2025-01-01")
        window.fields["variables"].set_text("rain")
        window.fields["stations"].set_text("A001")
        window.path_dialog = lambda *_: self.collection
        self.assertTrue(window.choose_collection())
        window.path_dialog = lambda *_: ROOT / "tests/fixtures/inmet-2025-a001.csv"
        window.start("import")
        until(lambda: not window.busy)
        self.assertIn("samples", window.status.get_text())
        self.assertIn("NetCDF", window.status.get_text())
        window.pages.set_current_page(1)
        def station_series():
            return "mm" in evaluate(window.web, 'document.querySelector("#readout")?.textContent || ""')
        until(station_series)
        body = evaluate(window.web, "document.body.innerText")
        self.assertEqual(evaluate(window.web, 'document.querySelector("#datasets").value'), "inmet/automatic/A001/rain")
        self.assertIn("0 mm", body)
        self.assertIn("0.3%", body)
        self.assertEqual(evaluate(window.web, 'document.querySelectorAll("td").length'), "13")
        self.assertEqual(evaluate(window.web, '!!document.querySelector(".leaflet-container")'), "true")

        window.source.set_active_id("ecmwf")
        for key in ("start", "end"):
            window.fields[key].set_text("2026-07-20")
        window.fields["variables"].set_text("")
        window.fields["bbox"].set_text("-0.1,-0.1,0.35,0.35")
        window.path_dialog = lambda *_: ROOT / "tests/fixtures/forecast/ecmwf.grib2"
        window.start("import")
        until(lambda: not window.busy)
        def grid_series():
            return "Grid cell" in evaluate(window.web, "document.body.innerText")
        until(grid_series)
        self.assertIn("2 samples", evaluate(window.web, "document.body.innerText"))
        evaluate(window.web, """
            chua.rectangle();
            map.fire("click", {latlng: L.latLng(0, 0)});
            map.fire("click", {latlng: L.latLng(0.25, 0.25)});
            true
        """)
        def area_series():
            return "valid area" in evaluate(window.web, 'document.querySelector("#readout").textContent')
        until(area_series)
        self.assertIn("Rectangle mean", evaluate(window.web, "document.body.innerText"))


if __name__ == "__main__":
    unittest.main()
