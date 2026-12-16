import { test, expect } from "@playwright/test";
import { execFileSync, spawn } from "node:child_process";
import { mkdtemp, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../../", import.meta.url));
const binary = join(
  root,
  "target/debug/chua" + (process.platform === "win32" ? ".exe" : ""),
);
const fixtures = join(root, "tests/fixtures");

async function withDashboard(page, paired, inspect) {
  const dir = await mkdtemp(join(process.env.CHUA_BROWSER_TEST_DIR, "ana-"));
  const collection = join(dir, "collection");
  const cli = (...args) =>
    execFileSync(binary, [...args, "--collection", collection], { cwd: root });
  cli(
    "import-ana-inspection",
    "--format",
    "hidroweb-csv",
    "--gaugings",
    join(fixtures, "ana-74100000-resumodescarga.csv"),
  );
  cli(
    "import-ana-inspection",
    "--format",
    "mdb-csv",
    "--curves",
    join(fixtures, "ana-inspection/curves.csv"),
    "--surveys",
    join(fixtures, "ana-inspection/surveys.csv"),
    "--points",
    join(fixtures, "ana-inspection/points.csv"),
  );
  if (paired) {
    for (const name of ["cotas", "vazoes"]) {
      // Shift one monthly fixture to a same-length month with a spot gauging.
      const path = join(dir, name + ".csv");
      const original = await readFile(
        join(fixtures, "ana-74100000-" + name + ".csv"),
        "latin1",
      );
      await writeFile(
        path,
        original.replace("01/05/2026", "01/03/2026"),
        "latin1",
      );
      cli(
        "import",
        "--source",
        "ana-conventional",
        "--stations",
        "74100000",
        "--file",
        path,
        "--start",
        "2026-03-17",
        "--end",
        "2026-03-19",
        "--source-timezone=-03:00",
      );
    }
  }

  const child = spawn(
    binary,
    [
      "dashboard",
      "--no-open",
      "--collection",
      collection,
      "--assets",
      join(root, "web/dist"),
    ],
    { env: { ...process.env, TMPDIR: dir }, stdio: ["ignore", "pipe", "pipe"] },
  );
  const lines = createInterface({ input: child.stdout });
  let stderr = "";
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  child.stderr.on("data", (chunk) => {
    stderr += chunk;
  });
  try {
    const url = await new Promise((resolve, reject) => {
      child.once("error", reject);
      child.once("exit", (code) =>
        reject(Error("Dashboard exited " + code + ": " + stderr)),
      );
      lines.once("line", resolve);
    });
    await page.goto(url, { waitUntil: "commit" });
    await inspect(page.locator("#ana-inspection"));
    expect(errors).toEqual([]);
    expect(stderr).toBe("");
  } finally {
    lines.close();
    child.kill();
    await new Promise((resolve) => {
      if (!child.pid || child.exitCode !== null || child.signalCode !== null)
        resolve();
      else child.once("exit", resolve);
    });
  }
}

test("ANA-only collection exposes gaugings, dated curves, and survey points", async ({
  page,
}) => {
  let releaseRegistry;
  const registry = new Promise((resolve) => {
    releaseRegistry = resolve;
  });
  await page.route("**/collection/registry.sqlite", async (route) => {
    await registry;
    await route.continue();
  });
  try {
    await withDashboard(page, false, async (panel) => {
      await expect(
        panel.getByRole("combobox", { name: "ANA station" }),
      ).toHaveValue("0");
      await expect(panel.getByRole("option", { name: "74100000" })).toHaveCount(
        1,
      );
      await expect(
        panel.getByRole("button", { name: "Spot gaugings (3)", exact: true }),
      ).toBeVisible();
      await expect(panel.getByText("10:53:00", { exact: true })).toHaveCount(2);
      await expect(panel.getByText("1630", { exact: true })).toBeVisible();
      await page.getByRole("button", { name: "Inspect rating curves", exact: true }).click();
      await expect(
        panel.getByRole("img", { name: /Stage–discharge scatter/ }),
      ).toBeVisible();
      await expect(panel.getByText("628.2628", { exact: true })).toBeVisible();
      const graph = panel.getByRole("img", { name: /Stage–discharge scatter/ });
      const bounds = await graph.boundingBox();
      await page.mouse.move(bounds.x + 120, bounds.y + 35);
      await page.mouse.down();
      await page.mouse.move(bounds.x + 210, bounds.y + 140);
      await page.mouse.up();
      const reset = panel.getByRole("button", { name: "Reset zoom" });
      await expect(reset).toBeEnabled();
      await reset.click();
      await expect(reset).toBeDisabled();
      await panel.getByRole("combobox", { name: "Chart", exact: true }).selectOption("2");
      await expect(panel.getByRole("img", { name: /Discharge residuals.*Source date/ })).toBeVisible();
      await panel.getByText("Measurements and residuals", { exact: true }).click();
      await expect(panel.getByRole("columnheader", { name: "Residual (m³/s)" })).toBeVisible();
      await panel.getByRole("combobox", { name: "Chart", exact: true }).selectOption("0");
      await panel
        .getByRole("combobox", { name: "Published validity" })
        .selectOption("1");
      await expect(
        panel.getByText("Source record", { exact: true }),
      ).toBeVisible();
      await expect(panel.getByText("0.02", { exact: true })).toBeVisible();
      await panel
        .getByRole("button", { name: "Cross sections (2)", exact: true })
        .click();
      await expect(
        panel.getByRole("img", {
          name: /Survey cross section.*Distance \(m\).*Elevation \(cm\)/,
        }),
      ).toBeVisible();
      await expect(panel.getByText("1145", { exact: true })).toBeVisible();
      await panel
        .getByRole("combobox", { name: "Cross-section survey" })
        .selectOption("1");
      await expect(
        panel.getByText("No vertical points are stored for this survey."),
      ).toBeVisible();

      const start = page.getByLabel("Start date", { exact: true });
      const end = page.getByLabel("End date", { exact: true });
      await start.fill("2018-02-23");
      await end.fill("2018-02-23");
      await expect(
        panel.getByRole("button", { name: "Spot gaugings (2)", exact: true }),
      ).toBeVisible();
      releaseRegistry();
      await expect(page.getByRole("status")).toHaveText(
        "This collection contains no datasets.",
      );
      await expect(start).toHaveValue("2018-02-23");
      await expect(end).toHaveValue("2018-02-23");
      await expect(
        panel.getByRole("button", { name: "Cross sections (0)", exact: true }),
      ).toBeVisible();
      await panel
        .getByRole("button", { name: "Spot gaugings (2)", exact: true })
        .click();
      await expect(panel.getByText("10:53:00", { exact: true })).toHaveCount(2);
      await start.fill("1900-01-01");
      await end.fill("1900-01-01");
      await page.getByRole("button", { name: "Inspect rating curves", exact: true }).click();
      await expect(panel.getByRole("img", { name: /Stage–discharge scatter/ })).toBeVisible();
      await panel.getByRole("combobox", { name: "Curve dates" }).selectOption("1");
      await expect(panel.getByText("No published curves in this date window.")).toBeVisible();
    });
  } finally {
    releaseRegistry();
  }
});

test("ANA level and flow plots use spot gaugings and shared dates", async ({
  page,
}) => {
  await withDashboard(page, true, async (panel) => {
    const variable = page.getByRole("combobox", {
      name: "Variable",
      exact: true,
    });
    await variable.selectOption("water_level");
    await expect(panel.getByText("74100000", { exact: true })).toBeVisible();
    await expect(
      panel.getByRole("combobox", { name: "ANA station" }),
    ).toHaveCount(0);
    await page.getByLabel("Start date", { exact: true }).fill("2026-03-17");
    await page.getByLabel("End date", { exact: true }).fill("2026-03-19");
    await expect(
      panel.getByRole("button", { name: "Spot gaugings (1)", exact: true }),
    ).toBeVisible();
    const orangePixels = () =>
      page.locator("#chart canvas").evaluate((canvas) => {
        const { data } = canvas
          .getContext("2d")
          .getImageData(0, 0, canvas.width, canvas.height);
        for (let i = 0; i < data.length; i += 4) {
          if (
            data[i] === 168 &&
            data[i + 1] === 62 &&
            data[i + 2] === 22 &&
            data[i + 3] === 255
          )
            return true;
        }
        return false;
      });
    await expect(page.locator("#gauging-key")).toBeVisible();
    await expect.poll(orangePixels).toBe(true);
    await variable.selectOption("discharge");
    await expect(page.locator("#readout")).toContainText("m3/s");
    await expect(page.locator("#gauging-key")).toBeVisible();
    await expect.poll(orangePixels).toBe(true);
    await expect(panel.getByText("675", { exact: true })).toBeVisible();
  });
});
