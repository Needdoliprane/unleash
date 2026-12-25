// SPDX-License-Identifier: Apache-2.0
import { defineConfig, devices } from "@playwright/test";

// Standard OVPT v5.2 — Étage 1 : interdiction stricte du mode `demo` / `user-journeys/`.
const mode = (process.env.OVPT_MODE ?? "qualif").trim().toLowerCase();
if (mode === "demo") {
  throw new Error(
    "ÉTANCHÉITÉ ÉTAGE 1 : OVPT_MODE=demo et user-journeys/ sont strictement réservés à l'Étage 2 après FREEZE-7OF7-GREEN.json.",
  );
}

export default defineConfig({
  testDir: ".",
  testMatch: "*.spec.ts",
  fullyParallel: false,
  workers: 1,
  retries: 0,
  timeout: 240_000,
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
      slowMo: Number(process.env.OVPT_SLOW_MO ?? "120"),
    },
    trace: "off",
    screenshot: "off",
    // La politique vidéo QA-only est pilotée par Pass5Session selon OVPT_TARGET_ENV (dev => off, qa/local-sqlite/proxy => 1080p 0 sous-titre).
    video: "off",
  },
});
