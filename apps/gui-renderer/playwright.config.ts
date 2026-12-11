// SPDX-License-Identifier: Apache-2.0

import { existsSync, readdirSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { defineConfig, devices } from "@playwright/test";

/**
 * Resolve a locally installed Chromium / Google Chrome executable so the E2E suite
 * runs 100% offline with zero browser download required.
 */
function resolveLocalChromiumExecutable(): string | undefined {
  const explicit = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH?.trim();
  if (explicit && existsSync(explicit)) {
    return explicit;
  }

  const cacheDirs = [
    process.env.PLAYWRIGHT_BROWSERS_PATH?.trim(),
    join(homedir(), "Library", "Caches", "ms-playwright"),
    join(homedir(), ".cache", "ms-playwright"),
  ].filter((dir): dir is string => Boolean(dir && existsSync(dir)));

  for (const cacheDir of cacheDirs) {
    try {
      const chromiumDirs = readdirSync(cacheDir)
        .filter((entry) => /^chromium-\d+$/.test(entry))
        .sort((a, b) => {
          const numA = Number.parseInt(a.replace("chromium-", ""), 10);
          const numB = Number.parseInt(b.replace("chromium-", ""), 10);
          return numB - numA;
        });

      for (const dir of chromiumDirs) {
        const candidates = [
          join(
            cacheDir,
            dir,
            "chrome-mac-arm64",
            "Google Chrome for Testing.app",
            "Contents",
            "MacOS",
            "Google Chrome for Testing",
          ),
          join(
            cacheDir,
            dir,
            "chrome-mac",
            "Google Chrome for Testing.app",
            "Contents",
            "MacOS",
            "Google Chrome for Testing",
          ),
          join(cacheDir, dir, "chrome-linux", "chrome"),
        ];
        for (const candidate of candidates) {
          if (existsSync(candidate)) {
            return candidate;
          }
        }
      }
    } catch {
      // Continue to fallback browser paths.
    }
  }

  const systemCandidates = [
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/usr/bin/google-chrome",
  ];
  for (const candidate of systemCandidates) {
    if (existsSync(candidate)) {
      return candidate;
    }
  }

  return undefined;
}

const baseURL = process.env.UNLEASH_E2E_BASE_URL?.trim() || "https://unleash.ovpt.localhost:17432";
const executablePath = resolveLocalChromiumExecutable();
const hostResolverRulesArg =
  "--host-resolver-rules=" +
  [
    "MAP sso.ovpt.test 127.0.0.1",
    "MAP unleash.ovpt.localhost 127.0.0.1",
    "MAP unleash-a.ovpt.localhost 127.0.0.1",
    "MAP unleash-b.ovpt.localhost 127.0.0.1",
    "MAP sso.dev.k8s.home.arpa 192.168.1.215",
    "MAP unleash.dev.k8s.home.arpa 192.168.1.215",
    "MAP sso.qa.k8s.home.arpa 192.168.1.230",
    "MAP unleash.qa.k8s.home.arpa 192.168.1.230",
  ].join(", ");

export default defineConfig({
  testDir: "./e2e",
  testMatch: "**/*.spec.ts",
  testIgnore: ["**/demos/**"],
  fullyParallel: false,
  workers: 1,
  retries: process.env.CI ? 1 : 0,
  timeout: 90_000,
  expect: {
    timeout: 15_000,
  },
  reporter: [
    ["list"],
    ["html", { open: "never", outputFolder: "playwright-report" }],
    ["json", { outputFile: "test-results/playwright-results.json" }],
  ],
  outputDir: "test-results",
  use: {
    baseURL,
    ignoreHTTPSErrors: true,
    locale: "fr-FR",
    timezoneId: "Europe/Paris",
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
    video: "off",
    viewport: { width: 1440, height: 900 },
    actionTimeout: 15_000,
    navigationTimeout: 30_000,
    launchOptions: {
      ...(executablePath ? { executablePath } : {}),
      args: [hostResolverRulesArg, "--disable-background-networking", "--no-first-run"],
    },
  },
  projects: [
    {
      name: "chromium-desktop",
      use: {
        ...devices["Desktop Chrome"],
        viewport: { width: 1440, height: 900 },
        ignoreHTTPSErrors: true,
        launchOptions: {
          ...(executablePath ? { executablePath } : {}),
          args: [hostResolverRulesArg, "--disable-background-networking", "--no-first-run"],
        },
      },
    },
  ],
});
