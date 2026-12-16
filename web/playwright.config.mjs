import { defineConfig } from "@playwright/test";
export default defineConfig({
  testDir: "tests",
  testMatch: "*.spec.mjs",
  outputDir: "../runs/browser-tests",
  globalSetup: "./tests/collection.mjs",
  use: {
    baseURL: "http://127.0.0.1:8177",
    viewport: { width: 1280, height: 900 },
    locale: "en-US",
    timezoneId: "America/Sao_Paulo",
  },
  projects: [
    { name: "chromium", use: { browserName: "chromium" } },
    { name: "firefox", use: { browserName: "firefox" } },
  ],
  webServer: {
    command: "python -m http.server 8177 --bind 127.0.0.1 --directory dist",
    url: "http://127.0.0.1:8177",
  },
});
