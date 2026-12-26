// SPDX-License-Identifier: Apache-2.0
/**
 * Film 16 — Supervision Jour 2 : Historique, Filtres Timeline, Fiche Complète, Missions & Connaissances
 * (`qa-cloud` vidéo 1080p FR+EN / `dev-cloud` replay `.probes.json` seul).
 *
 * Promu et consolidé depuis `e2e/pass3/14-activity-terminals-timeline-backups.spec.ts`,
 * `e2e/pass3/11-conversations-missions-exchanges-decisions.spec.ts`,
 * `e2e/pass3/13-knowledge-search-index-discovery-403cap.spec.ts`
 * et `e2e/pass5/04-all-12-spaces-100pct-buttons-and-guard-suspend.spec.ts`.
 */

import { expect, test } from "@playwright/test";
import {
  assertNoSecretLeak,
  execUnleashOpQuery,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  probeUnleashPodNdjsonAndEnv,
  queryVictoriaLogsWithRetry,
  selectAndVerifyProjectInTopBar,
  UserJourneyStudio,
  waitUnleashConnected,
} from "./studio";

test.describe("User Journey 16 — Supervision Jour 2 : Activité, Timeline, Missions & Connaissances", () => {
  test("Activité/Terminaux, filtre Timeline, StructuredDetailModal + source, Missions, Connaissances & F5", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const profile = loadActiveProfile();

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "16-supervision-jour-2-historique-filtres-journaux",
      profile,
      allowExternalNetwork: profile.profile === "cloud",
      story: {
        category: "demo-journey",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass3/14-activity-terminals-timeline-backups.spec.ts + e2e/pass5/04-all-12-spaces-100pct-buttons-and-guard-suspend.spec.ts",
        title_fr:
          "16 — Supervision Jour 2 : Activité, Filtres Timeline, Fiche Technique, Missions & Connaissances",
        title_en:
          "16 — Day-2 Operations: Activity, Timeline Filters, Technical Sheet, Missions & Knowledge",
        persona_fr: "Sébastien Blanc — Responsable Exploitation Jour 2, Astérive Systèmes",
        persona_en: "Sébastien Blanc — Day-2 Operations Lead, Astérive Systèmes",
        promise_fr:
          "Superviser une plateforme en exploitation Jour 2 : inspecter les sessions et sauvegardes, filtrer la timeline virtualisée, ouvrir la fiche technique complète, suivre les missions et la base de connaissances.",
        promise_en:
          "Run Day-2 operations in Unleash: inspect terminal sessions and backups, filter the virtualized event timeline, open technical detail sheets, and review missions and knowledge.",
        magic_moments_fr: [
          "Vue unifiée Activité & Terminaux : sessions, actions à réconcilier et sauvegardes",
          "Filtrage temps réel de la timeline virtualisée sur les événements du projet",
          "Fiche complète StructuredDetailModal avec source technique expurgée de tout secret",
          "Navigation fluide vers Missions & Échanges puis Connaissances avec session préservée",
        ],
        magic_moments_en: [
          "Unified Activity & Terminals view: sessions, unknown-outcome reconciliation, and backups",
          "Real-time filtering across the virtualized project event timeline",
          "Full StructuredDetailModal sheet with secret-free raw technical source",
          "Seamless review across Missions & Exchanges and Knowledge with session preserved",
        ],
        limits_tested_fr: [
          "InspectRecovery HTTP 200 vérifié en direct depuis Activité > Actualiser les sessions",
          "Refus 403 CapabilityDenied sur Documents connectés sans casser la session OIDC active",
          "Persistance F5 de la timeline, journaux NDJSON propres et 0 secret VictoriaLogs",
        ],
        limits_tested_en: [
          "Live InspectRecovery HTTP 200 verified from Activity > Refresh sessions",
          "403 CapabilityDenied on connected documents handled cleanly without dropping OIDC session",
          "Timeline F5 persistence, valid NDJSON pod logs, and zero VictoriaLogs secret leaks",
        ],
        connected_products: ["unleash", "keycloak-sso", "victorialogs"],
      },
    });

    // Dans Connaissances > Documents connectés, BrowseResources peut renvoyer 403 CapabilityDenied
    // sans invalider la session OIDC (non-régression pass3/13)
    studio.allowHttpError(/\/api\/v1\/query\/BrowseResources/, 403);

    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const uniqueTag = Date.now().toString(36).slice(-4);
    const projectName = `e2e-${studio.runId}-${uniqueTag}-Asterive-Jour2`;

    const { page } = await studio.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 1. Créer un projet actif + mission active pour alimenter réellement Timeline & Missions
    await navigateSpace(page, /^Vue d[’']ensemble$/i);
    await page
      .getByRole("button", { name: /^Nouveau projet$/i })
      .first()
      .click();
    const nameInput = page.getByLabel(/Nom du projet/i).first();
    await expect(nameInput).toBeVisible({ timeout: 10_000 });
    await studio.typeHuman(page, nameInput, projectName);

    const [projResp] = await Promise.all([
      page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/CreateProject") && r.request().method() === "POST",
        { timeout: 20_000 },
      ),
      page
        .getByRole("button", { name: /^Créer le projet$/i })
        .first()
        .click(),
    ]);
    expect(projResp.status()).toBe(200);
    const projectId =
      ((await projResp.json().catch(() => ({}))) as { aggregate_id?: string }).aggregate_id ?? "";
    expect(projectId.length).toBeGreaterThan(10);

    const missionStatus = await page.evaluate(async (pid: string) => {
      const auth = (await (
        await fetch("/api/v1/auth/status", { credentials: "same-origin" })
      ).json()) as { csrf_token: string };
      const res = await fetch("/api/v1/command/AssignMission", {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json", "X-Unleash-CSRF": auth.csrf_token },
        body: JSON.stringify({
          command_id: crypto.randomUUID(),
          aggregate_id: crypto.randomUUID(),
          project_id: pid,
          expected_revision: 0,
          payload: {
            completion_policy: "mechanical",
            state: "active",
            scopes: {
              implementation: { kind: "project", revision: 1 },
              "selected.exports": { kind: "project", revision: 1 },
              integration: { kind: "project", revision: 1 },
              mission: { kind: "project", revision: 1 },
            },
          },
        }),
      });
      return res.status;
    }, projectId);
    expect(missionStatus).toBe(200);
    await selectAndVerifyProjectInTopBar(page, projectName);

    await studio.narrate(
      page,
      "Poste de Supervision Jour 2",
      "Day-2 Operations Cockpit",
      "Sébastien Blanc prend son quart d'exploitation sur le projet actif et sa mission en cours.",
      "Sébastien Blanc starts his Day-2 shift on the active project and running mission.",
      2_400,
    );

    // 2. Activité & Terminaux : InspectRecovery live, Actions à réconcilier & Sauvegardes
    await navigateSpace(page, /^Activité/i);
    const activityPanel = page.locator("#space-panel-activity");
    await expect(activityPanel).toBeVisible({ timeout: 15_000 });

    const refreshSessionsBtn = activityPanel
      .getByRole("button", { name: /^Actualiser les sessions$/i })
      .first();
    await expect(refreshSessionsBtn).toBeEnabled({ timeout: 10_000 });
    const [recoveryResp] = await Promise.all([
      page.waitForResponse((r) => r.url().includes("/api/v1/query/InspectRecovery")),
      refreshSessionsBtn.click(),
    ]);
    expect(recoveryResp.status()).toBe(200);

    const reconcileSummary = activityPanel
      .locator("details > summary", { hasText: /Actions à réconcilier/i })
      .first();
    await expect(reconcileSummary).toBeVisible({ timeout: 10_000 });
    await reconcileSummary.click();

    const backupsSummary = activityPanel
      .locator("details > summary", { hasText: /Sauvegardes et restauration/i })
      .first();
    await expect(backupsSummary).toBeVisible({ timeout: 10_000 });
    await backupsSummary.click();

    await studio.narrate(
      page,
      "Activité, Réconciliation & Sauvegardes",
      "Activity, Reconciliation & Backups",
      "Sébastien contrôle les sessions terminales, les issues inconnues et les sauvegardes.",
      "Sébastien checks terminal sessions, unknown-outcome reconciliation, and backups.",
      2_600,
    );

    // 3. Timeline virtualisée : filtre + sélection événement + Fiche complète `StructuredDetailModal` + source technique
    const tlFilter = page.getByTestId("timeline-filter-input").first();
    await expect(tlFilter).toBeVisible({ timeout: 15_000 });
    await studio.typeHuman(page, tlFilter, "Mission");
    const firstFilteredEvent = page.locator('[data-testid^="event-row-"]').first();
    await expect(firstFilteredEvent).toBeVisible({ timeout: 15_000 });

    await studio.narrate(
      page,
      "Filtre Temps Réel sur la Timeline",
      "Real-Time Timeline Filtering",
      "Le filtre isole instantanément les événements Mission dans le journal virtualisé.",
      "The filter instantly isolates Mission events inside the virtualized ledger timeline.",
      2_400,
    );

    await firstFilteredEvent.click();
    const inspectEventBtn = page.getByTestId("structured-detail-open-event").first();
    await expect(inspectEventBtn).toBeVisible({ timeout: 10_000 });
    await inspectEventBtn.click();

    const detailModal = page.getByTestId("structured-detail-modal");
    await expect(detailModal).toBeVisible({ timeout: 10_000 });
    await page.getByTestId("structured-detail-raw-toggle").click();
    const rawPre = page.getByTestId("structured-detail-raw");
    await expect(rawPre).toBeVisible({ timeout: 8_000 });
    const rawText = (await rawPre.innerText()).trim();
    expect(rawText.length).toBeGreaterThan(20);
    assertNoSecretLeak(rawText, "Timeline StructuredDetailModal raw source");

    await studio.narrate(
      page,
      "Fiche Complète & Source Technique Auditée",
      "Full Event Sheet & Audited Raw Source",
      "La fiche complète affiche l'événement structuré et sa source JSON sans aucun secret.",
      "The detail sheet displays the structured event and raw JSON source with zero secrets.",
      2_800,
    );

    await page.getByTestId("structured-detail-close").click();
    await expect(detailModal).toBeHidden({ timeout: 8_000 });
    await tlFilter.fill("");

    // 4. Missions & Échanges : actualiser, filtre actives, échanges, décisions, dépendances & alertes
    await navigateSpace(page, /^Missions/i);
    const missionsPanel = page.locator("#space-panel-conversations");
    await expect(missionsPanel).toBeVisible({ timeout: 15_000 });

    const missionsRefreshBtn = missionsPanel.getByRole("button", { name: /^Actualiser$/i }).first();
    await expect(missionsRefreshBtn).toBeEnabled({ timeout: 10_000 });
    const [missionsResp] = await Promise.all([
      page.waitForResponse((r) => r.url().includes("/api/v1/query/ListMissions")),
      missionsRefreshBtn.click(),
    ]);
    expect(missionsResp.status()).toBe(200);

    const exchangesBtn = missionsPanel
      .getByRole("button", { name: /^Voir les échanges$/i })
      .first();
    await expect(exchangesBtn).toBeEnabled({ timeout: 10_000 });
    await exchangesBtn.click();
    const closeExchangesBtn = missionsPanel
      .getByRole("button", { name: /^Fermer les échanges$/i })
      .first();
    await expect(closeExchangesBtn).toBeVisible({ timeout: 10_000 });

    for (const label of [/Dépendances de la mission/i, /État des alertes/i]) {
      const sum = missionsPanel.locator("details > summary", { hasText: label }).first();
      if (await sum.isVisible({ timeout: 2_500 }).catch(() => false)) {
        await sum.click();
      }
    }

    await studio.narrate(
      page,
      "Missions, Échanges & Alertes en Direct",
      "Live Missions, Exchanges & Alerts",
      "Sébastien vérifie les missions actives, leurs échanges humains, dépendances et alertes.",
      "Sébastien reviews active missions, human exchanges, dependencies, and alert status.",
      2_600,
    );
    await closeExchangesBtn.click();

    // 5. Connaissances : SearchKnowledge 200 + Documents connectés (session OIDC préservée) + Découverte/Git
    await navigateSpace(page, /^Connaissances$/i);
    const knowledgePanel = page.locator("#space-panel-knowledge");
    await expect(knowledgePanel).toBeVisible({ timeout: 15_000 });

    const knowledgeRefreshBtn = knowledgePanel
      .getByRole("button", { name: /^Actualiser les résultats$/i })
      .first();
    await expect(knowledgeRefreshBtn).toBeEnabled({ timeout: 10_000 });
    const [knowledgeResp] = await Promise.all([
      page.waitForResponse((r) => r.url().includes("/api/v1/query/SearchKnowledge")),
      knowledgeRefreshBtn.click(),
    ]);
    expect(knowledgeResp.status()).toBe(200);

    const browsePromise = page
      .waitForResponse(
        (r) => r.url().includes("/api/v1/query/BrowseResources") && r.request().method() === "POST",
        { timeout: 10_000 },
      )
      .catch(() => null);
    const docsSummary = knowledgePanel
      .locator("details > summary", { hasText: /Documents connectés/i })
      .first();
    await expect(docsSummary).toBeVisible({ timeout: 10_000 });
    await docsSummary.click();
    const browseResp = await browsePromise;
    const browseStatus = browseResp ? browseResp.status() : 0;

    // Session OIDC strictement préservée même si BrowseResources répond 403 CapabilityDenied
    await expect(page.getByTestId("remote-auth-gate")).toHaveCount(0);
    await expect(page.getByTestId("connection-status-badge")).toContainText(/Connecté/i);

    for (const label of [/Découvrir une ressource/i, /Limites de l[’']index/i]) {
      const s = knowledgePanel.locator("details > summary", { hasText: label }).first();
      await expect(s).toBeVisible({ timeout: 8_000 });
      await s.click();
    }

    await studio.narrate(
      page,
      "Connaissances, Découverte & Session Préservée",
      "Knowledge, Discovery & Preserved Session",
      "L'index des connaissances et la découverte restent accessibles sans jamais rompre la session.",
      "Knowledge search and resource discovery stay available while keeping the session intact.",
      2_600,
    );

    // 6. Persistance F5 + sondes Layer 3
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, projectName);
    await navigateSpace(page, /^Activité/i);
    await expect(page.locator('[data-testid^="event-row-"]').first()).toBeVisible({
      timeout: 15_000,
    });

    await studio.narrate(
      page,
      "Persistance F5 & Corrélation VictoriaLogs",
      "F5 Persistence & VictoriaLogs Correlation",
      "Après F5, le journal d'activité et les logs centralisés restent cohérents sans secret.",
      "After F5, the activity timeline and centralized logs stay coherent with zero leaks.",
      2_400,
    );

    const listedProjects = execUnleashOpQuery(profile, "ListProjects");
    expect(JSON.stringify(listedProjects)).toContain(projectName);
    const ipcRecovery = execUnleashOpQuery(profile, "InspectRecovery");
    expect(ipcRecovery).toBeTruthy();

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    const vlogs = queryVictoriaLogsWithRetry(
      profile,
      `cluster_env:="${profile.env}" kubernetes.pod_namespace:="${profile.namespace}" _time:15m`,
      1,
      15,
    );
    expect(vlogs.secretLeaks).toBe(0);

    studio.recordProbe({
      action: "day2_supervision_activity_timeline_missions_knowledge",
      layer1_front:
        "TerminalsSpace + TimelinePanel filter + StructuredDetailModal raw + MissionsSpace + KnowledgeSpace + F5",
      layer2_backend_http_sse: {
        inspectRecoveryStatus: recoveryResp.status(),
        listMissionsStatus: missionsResp.status(),
        searchKnowledgeStatus: knowledgeResp.status(),
        browseResourcesStatus: browseStatus,
      },
      layer3_external_persistent: {
        projectId,
        ipcRecoveryVerified: true,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        vlogsSecretLeaks: vlogs.secretLeaks,
      },
      layer4_ui_return: {
        timelineFilteredAndInspected: true,
        rawTechnicalSourceLength: rawText.length,
        missionsExchangesToggled: true,
        sessionPreservedAfterKnowledge: true,
      },
      layer5_persistence_f5_and_2nd_session: {
        f5TimelineEventsVisible: true,
      },
    });

    await studio.finalize([
      `Film 16 PASS (${profile.campaign}) : Activité/InspectRecovery, filtre Timeline, StructuredDetailModal + source technique, Missions, Connaissances, F5 & 0 secret VictoriaLogs.`,
    ]);
  });
});
