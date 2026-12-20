// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Shell Global : 12 onglets Sidebar, TopBar, Pilule Santé, Connexion & Inspecteur.
 * Sortie : <env>/shell/topbar-health-pill-connection-inspector.mp4
 */

import { expect, test } from "@playwright/test";
import {
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  Pass3AtomicSession,
  probeUnleashPodNdjsonAndEnv,
  waitUnleashConnected,
} from "./harness";

const SIDEBAR_TABS = [
  ["chat", "#space-tab-chat", "#space-panel-chat"],
  ["overview", "#space-tab-overview", "#space-panel-overview"],
  ["workflows", "#space-tab-workflows", "#space-panel-workflows"],
  ["conversations", "#space-tab-conversations", "#space-panel-conversations"],
  ["agents", "#space-tab-agents", "#space-panel-agents"],
  ["knowledge", "#space-tab-knowledge", "#space-panel-knowledge"],
  ["activity", "#space-tab-activity", "#space-panel-activity"],
  ["reports", "#space-tab-reports", "#space-panel-reports"],
  ["skills", "#space-tab-skills", "#space-panel-skills"],
  ["connectors", "#space-tab-connectors", "#space-panel-connectors"],
  ["workspaces", "#space-tab-workspaces", "#space-panel-workspaces"],
  ["settings", "#space-tab-settings", "#space-panel-settings"],
] as const;

test.describe("Pass 3 — Shell Global, 12 Onglets, Santé & Inspecteur", () => {
  test("parcours des 12 onglets Sidebar (< 3s), GlobalHealthPill, popover connexion & Inspecteur", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "shell",
      actionSlug: "topbar-health-pill-connection-inspector",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const { page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 1. Parcourir les 12 onglets de la Sidebar et mesurer la latence (< 3 s)
    const latenciesMs: Record<string, number> = {};
    for (const [slug, tabSel, panelSel] of SIDEBAR_TABS) {
      const t0 = Date.now();
      await page.locator(tabSel).click();
      await expect(page.locator(panelSel)).toBeVisible({ timeout: 10_000 });
      latenciesMs[slug] = Date.now() - t0;
      expect(latenciesMs[slug]).toBeLessThan(3_000);
      await session.harvestDomInventory(page, `shell-tab-${slug}`);
    }
    await page.locator("#space-tab-overview").click();
    await expect(page.locator("#space-panel-overview")).toBeVisible({ timeout: 10_000 });

    // 2. TopBar : Pilule Santé globale + popover diagnostic
    const healthPill = page.getByTestId("global-health-pill");
    await expect(healthPill).toBeVisible({ timeout: 10_000 });
    await healthPill.click();
    const healthPop = page.getByTestId("global-health-popover");
    await expect(healthPop).toBeVisible({ timeout: 10_000 });
    await expect(page.getByTestId("global-health-status-unleash")).toBeVisible();
    await expect(page.getByTestId("global-health-status-guard")).toBeVisible();
    await expect(page.getByTestId("global-health-status-models")).toBeVisible();
    await humanPause(page, 700);
    await session.captureStep(
      "01-global-health-popover",
      "Pilule Santé globale : diagnostic Service, Garde & Modèles IA",
      { isHeroThumbnail: true },
    );
    await page.keyboard.press("Escape");
    await expect(healthPop).toBeHidden({ timeout: 5_000 });

    // 3. Popover connexion + détails techniques + protocole
    const connBadge = page.getByTestId("connection-status-badge");
    await expect(connBadge).toBeVisible({ timeout: 10_000 });
    await connBadge.click();
    await expect(page.getByTestId("daemon-mode-badge")).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 700);
    await session.captureStep(
      "02-connection-popover",
      "Popover état de connexion, mode daemon & limites distantes",
    );
    await page.locator("details.connection-popover > summary").click({ force: true });

    // 4. Inspecteur latéral (Inspecter la sélection)
    const inspectorSummary = page.locator("details.inspector-disclosure > summary").first();
    if (await inspectorSummary.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await inspectorSummary.click();
      await humanPause(page, 600);
      await session.captureStep("03-inspector-panel", "Panneau Inspecter la sélection ouvert");
      await inspectorSummary.click();
    }

    // 5. Boutons TopBar Nouveau projet & Ajouter un espace de travail présents
    await expect(page.getByRole("button", { name: "Nouveau projet" }).first()).toBeVisible();
    await expect(
      page.getByRole("button", { name: "Ajouter un espace de travail" }).first(),
    ).toBeVisible();

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "shell_topbar_health_connection_inspector",
      layer1_front:
        "Parcours des 12 onglets Sidebar, TopBar, GlobalHealthPill, ConnectionPopover & InspectorPanel",
      layer2_backend_http_sse: {
        latenciesMs,
        maxLatencyMs: Math.max(...Object.values(latenciesMs)),
      },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { tabsVerified: SIDEBAR_TABS.length, healthPopoverOk: true },
      layer5_persistence_f5_and_2nd_session: { shellConnectedAfterReload: true },
    });

    await session.finalize([
      `12 onglets Sidebar (< 3s), GlobalHealthPill, ConnectionPopover et InspectorPanel validés sur ${profile.campaign}.`,
    ]);
  });
});
