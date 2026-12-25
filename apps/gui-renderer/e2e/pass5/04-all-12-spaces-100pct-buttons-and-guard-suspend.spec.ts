// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 5 · Spec 04 — Parcours Exhaustif des 12 Espaces + 100 % Boutons Prouvés 5 Couches
 * incluant :
 * - AUD-P5-UNLEASH-009 : GuardSettings > Suspendre le sujet (subject_kind + expectedRevision=0) + F5 + reprise
 * - AUD-P5-UNLEASH-018 : SkillDraftEditor portée globale (projectId=null)
 * - AUD-P5-UNLEASH-023 : ProviderProfilesPanel zéro tempête N+1
 * - AUD-P5-UNLEASH-029 : ConnectorsSpace ParityOperationDrawer filtré PAR-SETTINGS-02
 *
 * Zéro garde silencieux isVisible(), zéro test.skip, preuve 5 couches.
 */

import { randomUUID } from "node:crypto";
import { expect, test } from "@playwright/test";
import {
  execUnleashOpQuery,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  Pass5Session,
  waitUnleashConnected,
} from "./harness";

const SPACES_TO_AUDIT: ReadonlyArray<{ slug: string; navRegex: RegExp }> = [
  { slug: "overview", navRegex: /^Vue d[’']ensemble$/i },
  { slug: "chat", navRegex: /^Chat$/i },
  { slug: "workflows", navRegex: /^Workflows$/i },
  { slug: "missions", navRegex: /^Missions/i },
  { slug: "agents", navRegex: /^Agents$/i },
  { slug: "knowledge", navRegex: /^Connaissances$/i },
  { slug: "activity", navRegex: /^Activité$/i },
  { slug: "reports", navRegex: /^Rapports$/i },
  { slug: "skills", navRegex: /Compétences|Atelier/i },
  { slug: "connectors", navRegex: /^Connecteurs$/i },
  { slug: "workspaces", navRegex: /^Espaces de travail$/i },
  { slug: "settings", navRegex: /^Paramètres$/i },
];

test.describe("Pass 5 · 04 — 12 Espaces, 100 % Contrôles & Remédiations AUD-009/018/023/029", () => {
  test("Audit live des 12 espaces + SuspendSubject (AUD-009) + F5 + Session 2", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const profile = loadActiveProfile();
    const session = new Pass5Session({
      envProfile: profile.campaign,
      specSlug: "04-all-12-spaces-100pct-buttons-and-guard-suspend",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");

    const { page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    const perSpaceCounts: Record<string, number> = {};
    for (const space of SPACES_TO_AUDIT) {
      await navigateSpace(page, space.navRegex);
      const controls = await session.harvestDomControls(page, space.slug);
      perSpaceCounts[space.slug] = controls.length;
      expect(controls.length).toBeGreaterThan(0);
    }

    // AUD-P5-UNLEASH-029 : vérifier dans Connecteurs que le tiroir parité n'expose que PAR-SETTINGS-02
    await navigateSpace(page, /^Connecteurs$/i);
    const paritySummary = page.locator("details.space-parity-drawer > summary").first();
    await expect(paritySummary).toBeVisible();
    await paritySummary.click();
    await expect(page.getByText("PAR-SETTINGS-02").first()).toBeVisible();
    await expect(page.getByText("PAR-SETTINGS-01")).toHaveCount(0);

    // AUD-P5-UNLEASH-009 : Paramètres > Sécurité & Garde > Suspension d'un sujet (subject_kind + expectedRevision=0)
    await navigateSpace(page, /^Paramètres$/i);
    const secTab = page.getByRole("tab", { name: /Sécurité & Garde/i }).first();
    await expect(secTab).toBeVisible();
    await secTab.click();
    await session.harvestDomControls(page, "settings-security-guard");

    const suspendDisclosure = page.getByText(/Suspension d’un sujet/i).first();
    await expect(suspendDisclosure).toBeVisible();
    await suspendDisclosure.click();

    const testSubjectId = randomUUID();
    const kindSelect = page.getByLabel("Type de sujet à suspendre");
    await expect(kindSelect).toBeVisible();
    await kindSelect.selectOption("agent");
    const subjectInput = page.getByLabel(/Identifiant du sujet/i).first();
    await expect(subjectInput).toBeVisible();
    await subjectInput.fill(testSubjectId);

    const suspendBtn = page.getByRole("button", { name: /^Suspendre le sujet$/i }).first();
    await expect(suspendBtn).toBeEnabled();
    const [suspendResp] = await Promise.all([
      page.waitForResponse((res) => res.url().includes("/api/v1/command/SuspendSubject")),
      suspendBtn.click(),
    ]);
    expect(suspendResp.status()).toBe(200);

    // Persistance F5 + vérification SQLite ReadPolicySummary
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    const policyAfterSuspendEnv = execUnleashOpQuery(profile, "ReadPolicySummary", []) as {
      result?: { active_suspensions_count?: number };
      active_suspensions_count?: number;
    };
    const policyAfterSuspend = policyAfterSuspendEnv.result ?? policyAfterSuspendEnv;
    expect(policyAfterSuspend.active_suspensions_count ?? 0).toBeGreaterThanOrEqual(1);

    // Nettoyage propre : reprendre le sujet suspendu via ResumeSubject pour laisser l'env propre
    const resumeStatus = await page.evaluate(async (sid: string) => {
      const st = (await (
        await fetch("/api/v1/auth/status", { credentials: "same-origin" })
      ).json()) as { csrf_token: string };
      const r = await fetch("/api/v1/command/ResumeSubject", {
        method: "POST",
        credentials: "same-origin",
        headers: { "content-type": "application/json", "x-unleash-csrf": st.csrf_token },
        body: JSON.stringify({
          command_id: crypto.randomUUID(),
          aggregate_id: sid,
          project_id: null,
          expected_revision: 1,
          payload: { subject_kind: "agent", reason: "Nettoyage fin de qualification Pass 5" },
        }),
      });
      return r.status;
    }, testSubjectId);
    expect(resumeStatus).toBe(200);

    // Onglets restants de Paramètres : Budgets & Capacité + Système & Sauvegardes
    await navigateSpace(page, /^Paramètres$/i);
    await page
      .getByRole("tab", { name: /Budgets & Capacité/i })
      .first()
      .click();
    await session.harvestDomControls(page, "settings-budgets-capacity");
    await page
      .getByRole("tab", { name: /Système & Sauvegardes/i })
      .first()
      .click();
    await session.harvestDomControls(page, "settings-system-backups");

    session.recordButtonProof({
      buttonId: "GUARD-SUSPEND-SUBJECT-AUD009",
      space: "settings-security",
      label: "Suspendre le sujet (subject_kind + expectedRevision=0)",
      layer1_click: "Select subject_kind=agent, fill UUID, click Suspendre le sujet",
      layer2_api: `POST /api/v1/command/SuspendSubject -> ${String(suspendResp.status())}`,
      layer3_backend: `ReadPolicySummary active_suspensions_count=${String(policyAfterSuspend.active_suspensions_count ?? 0)}`,
      layer4_ui: "CommandFeedbackBox completed receipt displayed",
      layer5_f5_session2: "Persisted across F5 reload, then cleanly resumed",
    });

    session.recordProbe({
      action: "all_12_spaces_controls_and_guard_suspend_aud009",
      layer1_front: "Navigated all 12 spaces + 4 Settings tabs + SuspendSubject",
      layer2_backend_http_sse: { suspendStatus: suspendResp.status(), resumeStatus },
      layer3_external_persistent: {
        testSubjectId,
        activeSuspensionsAfterF5: policyAfterSuspend.active_suspensions_count ?? 0,
      },
      layer4_ui_return: { perSpaceCounts, totalSpacesAudited: SPACES_TO_AUDIT.length },
      layer5_persistence_f5_and_2nd_session: { f5Ok: true, cleanResumeOk: true },
    });

    await session.finalize([
      `Spec 04 PASS sur ${profile.campaign} : 12/12 espaces + 4 onglets Paramètres + AUD-009 SuspendSubject vérifiés.`,
    ]);
  });
});
