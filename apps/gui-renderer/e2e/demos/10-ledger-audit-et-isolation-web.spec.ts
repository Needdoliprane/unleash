// SPDX-License-Identifier: Apache-2.0

import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

type PlaywrightCookie = Parameters<
  import("@playwright/test").BrowserContext["addCookies"]
>[0][number];

function loadStorageCookies(path: string): PlaywrightCookie[] {
  const parsed = JSON.parse(readFileSync(path, "utf8")) as { cookies?: PlaywrightCookie[] };
  return Array.isArray(parsed.cookies) ? parsed.cookies : [];
}

test.describe("Demo 10 — Ledger Durable, Isolation Multi-Orgs & RBAC 403", () => {
  test("comparaison structurée de rapports ledger, isolation Entreprise A (Astérive) vs Entreprise B (Béryl) et page 403 OVPT unleash-viewer", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const { secondaryUrlA, secondaryUrlB, secondaryStorageA, secondaryStorageB, demoControlUrl } =
      manifest;
    if (
      !secondaryUrlA ||
      !secondaryUrlB ||
      !secondaryStorageA ||
      !secondaryStorageB ||
      !demoControlUrl
    ) {
      throw new Error("URLs et storageState secondaires requis dans DemoManifest");
    }

    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-10`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "10-ledger-audit-et-isolation-web");

    try {
      // 1. ReportsSpace : comparaison réelle entre deux instantanés de rapport
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      await demo.goToSpace("reports");

      const compareSummary = page.locator("summary", { hasText: "Comparer avec un autre rapport" });
      await expect(compareSummary).toBeVisible({ timeout: 15_000 });
      await compareSummary.click();

      const compareCombo = page.getByRole("combobox", { name: "Rapport de comparaison" });
      await expect(compareCombo).toBeVisible({ timeout: 10_000 });
      await compareCombo.locator("..").getByRole("button").first().click();

      const secondReportOpt = page.getByRole("option").nth(1).or(page.getByRole("option").first());
      await expect(secondReportOpt.first()).toBeVisible({ timeout: 10_000 });
      await secondReportOpt.first().click();

      const compareRegion = page.getByRole("region", { name: "Résultats de la comparaison" });
      await expect(compareRegion).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1400);
      await demo.captureStep(
        1,
        "reports-ledger-comparison",
        "ReportsSpace — comparaison structurée entre deux instantanés du ledger",
      );

      // 2. Entreprise A (:17434) pré-authentifiée : Astérive visible en clair, zéro Béryl
      await context.clearCookies();
      await context.addCookies(loadStorageCookies(secondaryStorageA));
      await demo.openApp(secondaryUrlA);
      await demo.goToSpace("overview");

      const projectComboA = page.getByRole("combobox", { name: "Projet actif" });
      await expect(projectComboA).toHaveValue(/Astérive/, { timeout: 15_000 });
      await projectComboA.locator("..").getByRole("button").first().click();
      await expect(page.getByRole("option", { name: /Astérive/ }).first()).toBeVisible({
        timeout: 10_000,
      });
      await expect(page.locator("body")).not.toContainText("Béryl");
      await humanPause(page, 1400);
      await demo.captureStep(
        2,
        "tenant-a-asterive-isolated",
        "Entreprise A (:17434) : « [Entreprise A] Astérive » isolé",
      );

      // 3. Entreprise B (:17435) pré-authentifiée : Béryl visible en clair, zéro Astérive
      await context.clearCookies();
      await context.addCookies(loadStorageCookies(secondaryStorageB));
      await demo.openApp(secondaryUrlB);
      await demo.goToSpace("overview");

      const projectComboB = page.getByRole("combobox", { name: "Projet actif" });
      await expect(projectComboB).toHaveValue(/Béryl/, { timeout: 15_000 });
      await projectComboB.locator("..").getByRole("button").first().click();
      await expect(page.getByRole("option", { name: /Béryl/ }).first()).toBeVisible({
        timeout: 10_000,
      });
      await expect(page.locator("body")).not.toContainText("Astérive");
      await humanPause(page, 1400);
      await demo.captureStep(
        3,
        "tenant-b-beryl-isolated",
        "Entreprise B (:17435) : « [Entreprise B] Béryl » isolé, zéro fuite A↔B",
      );

      // 4. Contrôle RBAC fail-closed : rôle `unleash-viewer` -> HTTP 403 stylé OVPT
      const prepResp = await fetch(`${demoControlUrl}/viewer/prepare`, { method: "POST" });
      if (!prepResp.ok) {
        throw new Error(`Échec /viewer/prepare (HTTP ${String(prepResp.status)})`);
      }
      const viewerData = (await prepResp.json()) as {
        viewerDeniedUrl: string;
        cookies: PlaywrightCookie[];
      };
      demo.allowHttpError({ status: 403, urlPattern: /\/api\/v1\/auth\/oidc\/callback/ });
      demo.allowConsoleError(/status of 403|Failed to load resource/i);
      await context.clearCookies();
      await context.addCookies(viewerData.cookies);
      const probeBeforeViewer = await demo.probeBackend("before-viewer-403", {
        notes: "Baseline événements SQLite avant tentative OIDC unleash-viewer",
      });
      const deniedNav = await page.goto(viewerData.viewerDeniedUrl, {
        waitUntil: "domcontentloaded",
      });
      expect(deniedNav?.status()).toBe(403);
      await expect(page.locator("body")).toContainText(/403|refus|autorisation/i, {
        timeout: 15_000,
      });
      const probeAfterViewer = await demo.probeBackend("after-viewer-403-zero-write", {
        notes: "Sonde SQLite après refus 403 viewer : 0 écriture dans le ledger",
      });
      expect(Number(probeAfterViewer?.sqlite_tables.events_total ?? -1)).toBe(
        Number(probeBeforeViewer?.sqlite_tables.events_total ?? -2),
      );
      await humanPause(page, 1400);
      await demo.captureStep(
        4,
        "rbac-viewer-403-denied",
        "Refus RBAC 403 stylé OVPT pour unleash-viewer sans session créée",
      );

      await demo.finalize(context, {
        title: "10 — Ledger Durable, Isolation Multi-Orgs & RBAC 403",
        promise:
          "Comparaison d'instantanés du ledger durable, étanchéité complète Entreprise A (Astérive) ↔ Entreprise B (Béryl) en OIDC Keycloak et refus RBAC 403 fail-closed du rôle unleash-viewer.",
        deploymentMode:
          "Local natif + Docker Compose Multi-Instances (:17434 / :17435) + Keycloak OIDC",
        authProfile: "Pré-authentifié OIDC par instance + callback viewer 403 dédié",
        modelsUsed: [],
        specFile: "10-ledger-audit-et-isolation-web.spec.ts",
      });
    } finally {
      await context.close();
    }
  });
});
