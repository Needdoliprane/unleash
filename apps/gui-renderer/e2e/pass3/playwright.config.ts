// SPDX-License-Identifier: Apache-2.0
import { defineConfig, devices } from "@playwright/test";

export default defineConfig({
  testDir: ".",
  fullyParallel: false,
  workers: 1,
  retries: 0,
  timeout: 180_000,
  expect: {
    timeout: 25_000,
  },
  reporter: [["list"]],
  use: {
    ...devices["Desktop Chrome"],
    channel: "chrome",
    viewport: { width: 1920, height: 1080 },
    locale: "fr-FR",
    timezoneId: "Europe/Paris",
    colorScheme: "light",
    ignoreHTTPSErrors: true,
    launchOptions: {
      slowMo: Number(process.env.OVPT_SLOW_MO ?? "380"),
    },
    trace: "off",
    screenshot: "off",
    video: "off",
  },
});
