// SPDX-License-Identifier: Apache-2.0
import { defineConfig, devices } from "@playwright/test";

// Standard OVPT Pass 6 (M296 Phase B-1) — Étage 1 : interdiction stricte du mode `demo` / `user-journeys/`.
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
  timeout: 300_000,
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
    ignoreHTTPSErrors: false,
    launchOptions: {
      slowMo: Number(process.env.OVPT_SLOW_MO ?? "40"),
    },
    trace: "off",
    screenshot: "off",
    // Politique vidéo QA-only & recordHar pilotés explicitement par Pass6Session
    // (`dev-*` => video: "off" STRICT, 0 .mp4 ; `qa-*` / `local-sqlite` => 1080p +faststart, 0 ST/VTT).
    video: "off",
  },
});
