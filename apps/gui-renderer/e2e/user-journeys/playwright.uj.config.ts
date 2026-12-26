// SPDX-License-Identifier: Apache-2.0
import { defineConfig, devices } from "@playwright/test";

const targetEnv = (process.env.OVPT_TARGET_ENV ?? "qa").trim().toLowerCase();
const isDevReplay = targetEnv === "dev";
const slowMo = Number(process.env.OVPT_SLOW_MO ?? (isDevReplay ? "60" : "850"));

export default defineConfig({
  testDir: ".",
  testMatch: "*.spec.ts",
  fullyParallel: false,
  workers: 1,
  retries: 0,
  timeout: 420_000,
  expect: {
    timeout: 30_000,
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
      slowMo,
    },
    trace: "off",
    screenshot: "off",
    // Video recording is strictly controlled by UserJourneyStudio:
    // - QA & local-sqlite: 1920x1080 WebM staged outside user-journeys/ then encoded CRF 18 + 2 mov_text
    // - DEV (dev-cloud, dev-airgap): STRICT video: off (0 .mp4 retained under dev-*)
    video: "off",
  },
});
