import { test, expect } from "@playwright/test";
import { spawn } from "node:child_process";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { createInterface } from "node:readline";

test("CLI dashboard opens its collection and reads station and grid selections locally", async ({
  page,
}) => {
  const root = fileURLToPath(new URL("../../", import.meta.url));
  const dir = process.env.CHUA_BROWSER_TEST_DIR;
  const { inventory } = JSON.parse(
    await readFile(join(dir, "native.json"), "utf8"),
  );
  const cli = spawn(
    join(
      root,
      "target/debug/chua" + (process.platform === "win32" ? ".exe" : ""),
    ),
    [
      "dashboard",
      "--no-open",
      "--collection",
      join(dir, "collection"),
      "--assets",
      join(root, "web/dist"),
    ],
    { env: { ...process.env, TMPDIR: dir }, stdio: ["ignore", "pipe", "pipe"] },
  );
  const lines = createInterface({ input: cli.stdout });
  let stderr = "";
  cli.stderr.on("data", (chunk) => {
    stderr += chunk;
  });
  try {
    const url = await new Promise((resolve, reject) => {
      cli.once("error", reject);
      cli.once("exit", (code) =>
        reject(Error("Dashboard exited " + code + ": " + stderr)),
      );
      lines.once("line", resolve);
    });
    const origin = new URL(url).origin;
    const errors = [],
      external = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.context().route("**/*", (route) => {
      const request = route.request();
      if (
        new URL(request.url()).origin !== origin ||
        !["GET", "HEAD"].includes(request.method())
      ) {
        external.push(request.url());
        return route.abort();
      }
      return route.continue();
    });
    await page.goto(url);
    const picker = page.getByRole("combobox", { name: "Dataset", exact: true });
    await expect(picker.locator("option")).toHaveCount(inventory.length);
    await picker.selectOption("inmet/automatic/A001/rain");
    await expect(page.locator("#readout")).toContainText("0 mm");
    await expect(page.locator("td").first()).toHaveAttribute(
      "title",
      /2.0000 valid slot equivalents \/ 744 expected/,
    );
    await expect(page.locator("td").last()).toHaveAttribute(
      "title",
      /8760 expected/,
    );
    await page
      .getByRole("combobox", { name: "Product", exact: true })
      .selectOption("ifs");
    await expect(page.getByText("Grid cell · 2 samples")).toBeVisible();
    await page.getByRole("button", { name: "Fit extent" }).click();
    await page.getByRole("button", { name: "Draw rectangle" }).click();
    const map = page.locator("#map"),
      bounds = await map.boundingBox();
    await map.click({
      position: { x: bounds.width * 0.2, y: bounds.height * 0.08 },
    });
    await map.click({
      position: { x: bounds.width * 0.8, y: bounds.height * 0.92 },
    });
    await expect(page.locator("#readout")).toContainText("100.0% valid area");
    await page.reload();
    await expect(picker.locator("option")).toHaveCount(inventory.length);
    expect(errors).toEqual([]);
    expect(external).toEqual([]);
    expect(stderr).toBe("");
  } finally {
    lines.close();
    cli.kill();
    await new Promise((resolve) => {
      if (!cli.pid || cli.exitCode !== null || cli.signalCode !== null) resolve();
      else cli.once("exit", resolve);
    });
  }
});
