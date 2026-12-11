// SPDX-License-Identifier: Apache-2.0

import fs from "node:fs";
import { expect, test, type BrowserContext } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

interface SavedStorageCookie {
  name: string;
  value: string;
  domain: string;
  path: string;
  expires: number;
  httpOnly: boolean;
  secure: boolean;
  sameSite: "Strict" | "Lax" | "None";
}

type PlaywrightCookie = Parameters<BrowserContext["addCookies"]>[0][number];

function loadCookiesForOrigin(storageFile: string, targetOrigin: string): PlaywrightCookie[] {
  const raw = JSON.parse(fs.readFileSync(storageFile, "utf-8")) as {
    cookies?: SavedStorageCookie[];
  };
  const list = raw.cookies ?? [];
  const cookies: PlaywrightCookie[] = [];
  for (const c of list) {
    if (c.name.startsWith("__Host-")) {
      cookies.push({
        name: c.name,
        value: c.value,
        url: targetOrigin,
        expires: c.expires,
        httpOnly: c.httpOnly,
        secure: c.secure,
        sameSite: c.sameSite,
      });
    } else {
      cookies.push({
        name: c.name,
        value: c.value,
        domain: c.domain.replace(/^\./, ""),
        path: c.path || "/",
        expires: c.expires,
        httpOnly: c.httpOnly,
        secure: c.secure,
        sameSite: c.sameSite,
      });
    }
  }
  return cookies;
}

test.describe("Demo 10 — Ledger Durable, Isolation Multi-Orgs & RBAC 403", () => {
  test("rapports ledger, isolation Entreprise A <-> Entreprise B (:17434/:17435) et 403 unleash-viewer", async ({
    page,
    context,
    request,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "10-ledger-audit-et-isolation-web");
    demo.allowHttpError({ status: 403, urlPattern: /\/api\/v1\/auth\/oidc\/callback/ });
    demo.allowConsoleError(/403|Failed to load resource/i);
    await demo.attach();

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
    await demo.goToSpace("reports");

    const reportsPanel = page.locator("#space-panel-reports");
    await expect(reportsPanel).toBeVisible({ timeout: 15_000 });
    await humanPause(page, 1400);
    await demo.captureStep(
      1,
      "rapports-ledger-durables",
      "Rapports et instantanés du ledger SQLite",
    );

    const compareBtn = reportsPanel.getByRole("button", { name: /Comparer/i }).first();
    if (
      (await compareBtn.isVisible().catch(() => false)) &&
      (await compareBtn.isEnabled().catch(() => false))
    ) {
      await compareBtn.click();
      await humanPause(page, 1300);
      await demo.captureStep(
        2,
        "comparaison-snapshots",
        "Comparaison structurée de deux instantanés ledger",
      );
    }

    if (manifest.secondaryUrlA && manifest.secondaryStorageA) {
      await context.clearCookies();
      await context.addCookies(
        loadCookiesForOrigin(manifest.secondaryStorageA, manifest.secondaryUrlA),
      );
      await page.goto(manifest.secondaryUrlA, { waitUntil: "domcontentloaded", timeout: 25_000 });
      await expect(page.getByRole("banner")).toContainText(/Entreprise A|Astérive/i, {
        timeout: 20_000,
      });
      const textA = await page.locator("body").innerText();
      expect(textA).not.toMatch(/Béryl|Entreprise B/i);
      await humanPause(page, 1600);
      await demo.captureStep(
        3,
        "isolation-entreprise-a",
        "Entreprise A (:17434, session OIDC user1-a) : projet Astérive uniquement, zéro fuite Entreprise B",
      );
    }

    if (manifest.secondaryUrlB && manifest.secondaryStorageB) {
      await context.clearCookies();
      await context.addCookies(
        loadCookiesForOrigin(manifest.secondaryStorageB, manifest.secondaryUrlB),
      );
      await page.goto(manifest.secondaryUrlB, { waitUntil: "domcontentloaded", timeout: 25_000 });
      await expect(page.getByRole("banner")).toContainText(/Entreprise B|Béryl/i, {
        timeout: 20_000,
      });
      const textB = await page.locator("body").innerText();
      expect(textB).not.toMatch(/Astérive|Entreprise A/i);
      await humanPause(page, 1600);
      await demo.captureStep(
        4,
        "isolation-entreprise-b",
        "Entreprise B (:17435, session OIDC user1-b) : projet Béryl uniquement, zéro fuite Entreprise A",
      );
    }

    let viewerUrl = manifest.viewerDeniedUrl;
    let viewerCookies: PlaywrightCookie[] =
      manifest.viewerStorageState && manifest.secondaryUrlA
        ? loadCookiesForOrigin(manifest.viewerStorageState, manifest.secondaryUrlA)
        : [];
    if (manifest.demoControlUrl) {
      const prepResp = await request
        .post(`${manifest.demoControlUrl}/viewer/prepare`, { data: {} })
        .catch(() => null);
      if (prepResp && prepResp.ok()) {
        const prepJson = (await prepResp.json()) as {
          viewerDeniedUrl?: string;
          cookies?: SavedStorageCookie[];
        };
        if (prepJson.viewerDeniedUrl && Array.isArray(prepJson.cookies)) {
          viewerUrl = prepJson.viewerDeniedUrl;
          viewerCookies = prepJson.cookies.map((c) => ({
            name: c.name,
            value: c.value,
            domain: c.domain.replace(/^\./, ""),
            path: c.path || "/",
            expires: c.expires,
            httpOnly: c.httpOnly,
            secure: c.secure,
            sameSite: c.sameSite,
          }));
        }
      }
    }

    if (viewerUrl && viewerCookies.length > 0) {
      await context.clearCookies();
      await context.addCookies(viewerCookies);
      const resp = await page.goto(viewerUrl, {
        waitUntil: "domcontentloaded",
        timeout: 25_000,
      });
      expect(resp?.status()).toBe(403);
      await expect(page.locator("body")).toContainText(/403|refus|autorisé|viewer/i, {
        timeout: 10_000,
      });
      await humanPause(page, 1600);
      await demo.captureStep(
        5,
        "refus-rbac-viewer-403",
        "Contrôle RBAC unleash-web : rôle unleash-viewer refusé HTTP 403 avec page OVPT stylée",
      );
    }

    await demo.assertNoSecretLeakInDom();
    await demo.finalize(context, {
      title: "10 — Ledger Durable, Isolation Multi-Orgs & RBAC 403",
      promise:
        "Audit des rapports ledger, isolation étanche multi-instances Entreprise A (:17434) <-> Entreprise B (:17435) en OIDC Keycloak PKCE pré-authentifié, et refus HTTP 403 sur le rôle unleash-viewer.",
      deploymentMode: "Local natif + Docker Compose multi-orgs OIDC Keycloak (:17434 / :17435)",
      authProfile: "none (natif) + oidc Keycloak PKCE S256 pré-authentifié",
      modelsUsed: ["Aucun (ledger audit, isolation multi-tenant et RBAC)"],
      specFile: "apps/gui-renderer/e2e/demos/10-ledger-audit-et-isolation-web.spec.ts",
    });
  });
});
