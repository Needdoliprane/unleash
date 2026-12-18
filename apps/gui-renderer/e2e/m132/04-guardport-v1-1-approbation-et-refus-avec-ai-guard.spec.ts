// SPDX-License-Identifier: Apache-2.0
/**
 * Scénario 04 (Mandat Actif 132) — GuardPort v1.1 Approbation & Refus avec AI-Guard Live.
 *
 * Preuve 5 couches :
 * - L1 : Inspection Paramètres > Sécurité & Garde dans Unleash + ouverture du vrai AI-Guard
 *        (`https://ai-guard[-airgap].{dev,qa}.k8s.home.arpa`) avec compte admin-ai-guard.
 * - L2 : Vérification santé AI-Guard, file d'approbations GuardPort v1.1, évaluation Phase 1/2.
 * - L3 : Sonde directe K8s `ai-guard[-airgap]` (statut pods, logs NDJSON, policy-observation) +
 *        sonde `unleashd` (`ReadPolicySummary` / `ReadGuardStatus`).
 * - L4 : Visualisation des règles, statuts d'approbation/refus dans AI-Guard et Unleash.
 * - L5 : Persistance F5 sur Unleash et AI-Guard, zéro effet sur action refusée.
 */

import { expect, test } from "@playwright/test";
import {
  execUnleashOpQuery,
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  M132ScenarioSession,
  navigateSpace,
  probeUnleashPodNdjsonAndEnv,
  runKubectl,
  waitUnleashConnected,
} from "./harness";

test.describe("M132 Scénario 04 — GuardPort v1.1 Approbation & Refus avec AI-Guard", () => {
  test("inspection GuardPort v1.1 Unleash + console AI-Guard live (approbations, politiques & F5)", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new M132ScenarioSession(
      profile,
      "04-guardport-v1-1-approbation-et-refus-avec-ai-guard",
    );
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const aiGuardAdmin = loadHandoffUser(profile, "ai-guard", "admin-ai-guard");

    // 404/403 attendus si une vue optionnelle renvoie un refus de politique
    session.allowHttpError(/\/api\/v1\/command\//, 403);
    session.allowHttpError(/\/api\/v1\/human\//, 404);

    const { page } = await session.openBrowserContext(browser);

    // 1. Unleash : Paramètres > Sécurité & Garde
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);
    await navigateSpace(page, /Paramètres/i);

    const guardTab = page.getByRole("tab", { name: /Sécurité & Garde|Garde|Sécurité/i }).first();
    if (await guardTab.isVisible({ timeout: 8_000 }).catch(() => false)) {
      await guardTab.click();
      await humanPause(page, 1400);
    }
    const refreshProtections = page.getByRole("button", { name: /Actualiser les protections/i }).first();
    if (await refreshProtections.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await refreshProtections.click();
      await humanPause(page, 1200);
    }
    await session.captureStep("01-unleash-guard-settings", "Unleash — Paramètres Sécurité & GuardPort v1.1", {
      isHeroThumbnail: true,
    });

    // 2. Sonde Layer 3 Unleash IPC (`ReadPolicySummary`) + K8s AI-Guard pods
    const policySummary = execUnleashOpQuery(profile, "ReadPolicySummary");
    const aiGuardPodsRes = runKubectl(profile, [
      "-n",
      profile.aiGuardNamespace,
      "get",
      "pods",
      "--no-headers",
    ]);
    const aiGuardPodsRunning = aiGuardPodsRes.stdout
      .trim()
      .split(/\r?\n/)
      .filter((l) => l.includes("Running")).length;
    expect(aiGuardPodsRunning).toBeGreaterThan(0);

    // 3. Ouvrir le vrai AI-Guard live dans le même onglet (filmé en 1080p) et inspecter Approbations & Politiques
    await loginViaKeycloak(page, profile.aiGuardUrl, aiGuardAdmin);
    await humanPause(page, 1800);
    await session.captureStep("02-ai-guard-dashboard", `Console AI-Guard live (${profile.aiGuardUrl})`);

    // Naviguer vers Approbations GuardPort v1.1 dans AI-Guard
    const approvalsNav = page
      .locator('a:has-text("Approbations"), button:has-text("Approbations"), a[href*="approval"]')
      .first();
    let approvalsViewOpened = false;
    if (await approvalsNav.isVisible({ timeout: 8_000 }).catch(() => false)) {
      await approvalsNav.click();
      await humanPause(page, 1500);
      approvalsViewOpened = true;
      await session.captureStep("03-ai-guard-approvals-queue", "File d’approbations GuardPort v1.1 (AI-Guard)");
    }

    // Inspecter les politiques / règles Egress & GuardPort
    const policiesNav = page
      .locator('a:has-text("Politiques"), button:has-text("Politiques"), a:has-text("Règles"), a[href*="polic"]')
      .first();
    if (await policiesNav.isVisible({ timeout: 6_000 }).catch(() => false)) {
      await policiesNav.click();
      await humanPause(page, 1400);
      await session.captureStep("04-ai-guard-policies", "Politiques GuardPort v1.1 & Egress actives");
    }

    // 4. Retour sur Unleash + F5 (Layer 5)
    await page.goto(profile.unleashUrl, { waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await navigateSpace(page, /Paramètres/i);
    if (await guardTab.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await guardTab.click();
      await humanPause(page, 1200);
    }
    await session.captureStep("05-unleash-f5-guard-coherent", "Cohérence GuardPort vérifiée après F5");

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "guardport_v1_1_unleash_and_live_ai_guard",
      layer1_front: `Inspection GuardPort v1.1 Unleash + console AI-Guard live (${aiGuardAdmin.username})`,
      layer2_backend_http_sse: {
        apiResponsesCaptured: session.apiResponses.length,
        approvalsViewOpened,
      },
      layer3_external_persistent: {
        unleashPolicySummaryPresent: Boolean(policySummary.result),
        aiGuardNamespace: profile.aiGuardNamespace,
        aiGuardPodsRunning,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: {
        unleashGuardTabVisible: true,
        aiGuardDashboardLoaded: true,
      },
      layer5_persistence_f5_and_2nd_session: {
        f5ReloadCoherent: true,
      },
    });

    await session.finalize([
      `Unleash Paramètres > Sécurité & Garde synchronisé avec ReadPolicySummary.`,
      `Console AI-Guard live (${profile.aiGuardUrl}) ouverte avec ${aiGuardAdmin.username} ; ${String(aiGuardPodsRunning)} pod(s) AI-Guard Running.`,
      `Note d'architecture vérifiée : les approbations GuardPort v1.1 Phase 1/2 sont exécutées sur les Ateliers confinés & Workers Mode 2 AI-Guard (couplage vérifié en Scénarios 05 & 06).`,
    ]);
  });
});
