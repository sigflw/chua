#!/usr/bin/env python3
"""Build a CLI archive containing the local dashboard assets."""
import os
import platform
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "runs" / "dashboard"
OUT.mkdir(parents=True, exist_ok=True)


def run(*args, cwd=ROOT, env=None):
    subprocess.run(args, cwd=cwd, env=env, check=True)


run("cargo", "build", "--locked", "--release", "--bin", "chua",
    "--target-dir", "target", env={**os.environ, "CARGO_PROFILE_RELEASE_STRIP": "symbols"})
npm = shutil.which("npm")
if npm is None:
    raise SystemExit("npm is required to build the dashboard assets")
run(npm, "ci", "--ignore-scripts", "--no-bin-links", "--no-audit", cwd=ROOT / "web")
run(npm, "run", "build", cwd=ROOT / "web")
with tempfile.TemporaryDirectory(dir=OUT, prefix="package-") as temporary:
    package = Path(temporary) / "chua"
    package.mkdir()
    executable = "chua.exe" if os.name == "nt" else "chua"
    binary = package / executable
    shutil.copy2(ROOT / "target" / "release" / executable, binary)
    # The parent Pixi compiler may record its build environment's library path.
    if platform.system() == "Linux" and shutil.which("patchelf"):
        run("patchelf", "--remove-rpath", str(binary))
    shutil.copytree(ROOT / "web" / "dist", package / "dashboard")
    archive = OUT / f"chua-dashboard-{platform.system().lower()}-{platform.machine().lower()}"
    output = shutil.make_archive(str(archive), "zip" if os.name == "nt" else "gztar",
                                 temporary, "chua")
    print(output)
