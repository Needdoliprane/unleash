// SPDX-License-Identifier: Apache-2.0

import { existsSync, readdirSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { defineConfig, devices } from "@playwright/test";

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

const baseURL = process.env.UNLEASH_DEMO_BASE_URL?.trim() || "http://127.0.0.1:27450";
const storageState = process.env.UNLEASH_DEMO_STORAGE_STATE?.trim() || undefined;
const slowMo = Number.parseInt(process.env.UNLEASH_DEMO_SLOW_MO?.trim() || "580", 10);
const executablePath = resolveLocalChromiumExecutable();
const hostResolverRulesArg =
  "--host-resolver-rules=" +
  [
    "MAP sso.ovpt.test 127.0.0.1",
    "MAP unleash.ovpt.localhost 127.0.0.1",
    "MAP unleash-a.ovpt.localhost 127.0.0.1",
    "MAP unleash-b.ovpt.localhost 127.0.0.1",
    "MAP unleash-native.ovpt.localhost 127.0.0.1",
    "MAP sso.dev.k8s.home.arpa 192.168.1.215",
    "MAP unleash.dev.k8s.home.arpa 192.168.1.215",
    "MAP sso.qa.k8s.home.arpa 192.168.1.230",
    "MAP unleash.qa.k8s.home.arpa 192.168.1.230",
  ].join(", ");

export default defineConfig({
  testDir: "./e2e/demos",
  testMatch: "**/*.spec.ts",
  fullyParallel: false,
  workers: 1,
  retries: 0,
  timeout: 180_000,
  expect: {
    timeout: 25_000,
  },
  reporter: [["list"]],
  outputDir: process.env.UNLEASH_DEMO_TMP_DIR?.trim() || "test-results/demo-runs",
  use: {
    baseURL,
    ...(storageState ? { storageState } : {}),
    ...(process.env.UNLEASH_DEMO_LAUNCH_TOKEN
      ? {
          extraHTTPHeaders: {
            Authorization: `Bearer ${process.env.UNLEASH_DEMO_LAUNCH_TOKEN}`,
          },
        }
      : {}),
    ignoreHTTPSErrors: true,
    locale: "fr-FR",
    timezoneId: "Europe/Paris",
    trace: "off",
    screenshot: "off",
    viewport: { width: 1920, height: 1080 },
    video: {
      mode: "on",
      size: { width: 1920, height: 1080 },
    },
    actionTimeout: 20_000,
    navigationTimeout: 30_000,
    launchOptions: {
      ...(executablePath ? { executablePath } : {}),
      slowMo: Number.isFinite(slowMo) ? slowMo : 580,
      args: [hostResolverRulesArg, "--disable-background-networking", "--no-first-run"],
    },
  },
  projects: [
    {
      name: "chromium-demo",
      use: {
        ...devices["Desktop Chrome"],
        viewport: { width: 1920, height: 1080 },
        ignoreHTTPSErrors: true,
        video: {
          mode: "on",
          size: { width: 1920, height: 1080 },
        },
        launchOptions: {
          ...(executablePath ? { executablePath } : {}),
          slowMo: Number.isFinite(slowMo) ? slowMo : 580,
          args: [hostResolverRulesArg, "--disable-background-networking", "--no-first-run"],
        },
      },
    },
  ],
});
