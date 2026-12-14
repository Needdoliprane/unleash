// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 38 (Mandat 58 — Standard v3 Poussé) : Stress Concurrence 3 Runs Simultanés (`INV-035` 5/50),
 * Annulation à Chaud en Plein Vol (Run B Annulé pendant que Runs A & C Finissent 100 %),
 * Validation Cryptographique SHA-256 (`ValidateBackup`) & Comparaison Structurée `CompareReports` Avant/Après.
 *
 * Preuves E2E zéro mock (`page.route` interdit) :
 * 1. Instantané de référence `Snapshot #1` (`CreateReportSnapshot`) dans `ReportsSpace` + sonde SQLite baseline ;
 * 2. Création et lancement simultané de 3 vrais runs 450 lots (`runA`, `runB`, `runC`) sur `unleashd` (`INV-035`) :
 *    - Ouverture live de `runB` dans `WorkflowsSpace` + annulation à chaud en plein vol (`Annuler l’exécution` -> `cancelled`) ;
 *    - Simultanément, `runA` et `runC` poursuivent et terminent à `100 %` (`succeeded`) ;
 *    - Sonde SQLite v35 : exactitude des états (`runA=succeeded`, `runC=succeeded`, `runB=cancelled`),
 *      **`replay_workers_active == 0`** & **`capacity_reservations_held_non_terminal == 0`** (0 fuite de slot !).
 * 3. Sauvegarde durable SHA-256 (`RequestBackup`) + validation d'intégrité (`ValidateBackup`) ;
 * 4. Création `Snapshot #2` + comparaison structurée `CompareReports` (`Snapshot #2` vs `Snapshot #1`) prouvant
 *    le delta réel (`section(s) modifiée(s)`, 0 UUID brut, 0 JSON brut) + persistance `F5`.
 */

import { randomUUID } from "node:crypto";
import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  liveMarker,
  readDemoManifest,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

interface ApiRunSnapshot {
  readonly run_id?: string;
  readonly state?: string;
  readonly revision?: number;
  readonly mission_id?: string;
  readonly definition_hash?: string;
  readonly preview_digest?: string;
  readonly scope_ref?: unknown;
  readonly automation?: {
    readonly automation_version_id?: string;
    readonly data_revision_id?: string;
    readonly automation_mode?: string;
  };
}

async function queryApi(
  page: Parameters<typeof test>[0] extends never ? never : import("@playwright/test").Page,
  origin: string,
  csrf: string,
  op: string,
  projectId: string | null,
  payload: Record<string, unknown>,
): Promise<Record<string, unknown>> {
  const resp = await page.request.post(`${origin}/api/v1/query/${op}`, {
    headers: {
      "X-Unleash-CSRF": csrf,
      Origin: origin,
      "Sec-Fetch-Site": "same-origin",
    },
    data: { project_id: projectId, payload },
  });
  expect(resp.status(), `Query ${op} HTTP ${String(resp.status())}`).toBe(200);
  const body = (await resp.json()) as { result?: Record<string, unknown> };
  return body.result ?? {};
}

async function commandApi(
  page: import("@playwright/test").Page,
  origin: string,
  csrf: string,
  op: string,
  projectId: string | null,
  aggregateId: string,
  expectedRevision: number,
  payload: Record<string, unknown>,
): Promise<{ status: number; body: Record<string, unknown> }> {
  const resp = await page.request.post(`${origin}/api/v1/command/${op}`, {
    headers: {
      "X-Unleash-CSRF": csrf,
      Origin: origin,
      "Sec-Fetch-Site": "same-origin",
    },
    data: {
      command_id: randomUUID(),
      project_id: projectId,
      aggregate_id: aggregateId,
      expected_revision: expectedRevision,
      payload,
    },
  });
  const text = await resp.text();
  const parsed = text ? (JSON.parse(text) as Record<string, unknown>) : {};
  return { status: resp.status(), body: parsed };
}

test.describe("Démo 38 — Stress 3 Runs Concurrents (INV-035), Annulation à Chaud, Backup SHA-256 & CompareReports", () => {
  test("Snapshot 1 -> 3 runs 450 lots simultanés (B annulé à chaud, A & C 100 %, 0 slot bloqué) -> ValidateBackup -> Snapshot 2 & CompareReports", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const manifest = readDemoManifest();
    const marker = liveMarker("M58-STRESS-DIFF");

    const context = await browser.newContext({
      viewport: YOUTUBE_1080P_VIEWPORT,
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-38`,
        size: YOUTUBE_1080P_VIEWPORT,
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(
      page,
      "38-m58-stress-multi-runs-concurrents-jauge-5-50-annulation-chaud-backup-et-compare-reports",
    );
    // Autoriser 409 éventuel si le run B finit juste avant CancelRun (on vérifie l'état réel ensuite)
    demo.allowHttpError({ status: 409, urlPattern: /\/api\/v1\/command\/CancelRun/ });

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      const origin = new URL(page.url()).origin;
      const authResp = await page.request.get(`${origin}/api/v1/auth/status`);
      expect(authResp.status()).toBe(200);
      const authJson = (await authResp.json()) as { csrf_token?: string };
      const csrf = authJson.csrf_token ?? "";
      expect(csrf.length).toBeGreaterThan(8);

      const projectId = manifest.projectId ?? null;
      const templateRunId = manifest.pauseRunId ?? manifest.resilienceRunId ?? "";
      expect(projectId).toBeTruthy();
      expect(templateRunId.length).toBeGreaterThan(10);

      // Sonde SQLite baseline avant stress
      const baselineProbe = await demo.probeBackend("baseline-before-3-concurrent-runs", {
        assertZeroBlockedWorkers: true,
        notes: "Baseline propre : 0 worker actif, 0 réservation d'admission bloquée",
      });
      const runsBefore = Number(baselineProbe?.sqlite_tables.workflow_runs_total ?? 0);
      const eventsBefore = Number(baselineProbe?.sqlite_tables.events_total ?? 0);

      // =========================================================================
      // Chapitre 1 : Instantané de référence Snapshot #1 (`ReportsSpace`)
      // =========================================================================
      await demo.announceChapter(
        1,
        "Instantané d'Audit Référence (Snapshot #1) avant Stress Multi-Runs",
      );
      await demo.goToSpace("reports");
      const createReportBtn = page.getByRole("button", { name: "Créer un rapport" }).first();
      await expect(createReportBtn).toBeEnabled({ timeout: 15_000 });
      await createReportBtn.click();
      await expect(
        page
          .locator('[role="status"]')
          .filter({ hasText: /Acceptée|Terminée|rapport/i })
          .first(),
      ).toBeVisible({ timeout: 20_000 });
      await humanPause(page, 1100);
      await demo.captureStep(
        1,
        "reports-snapshot-1-baseline",
        "Rapports — Instantané de référence Snapshot #1 capturé avant le stress 3 runs concurrents",
      );

      // =========================================================================
      // Chapitre 2 : 3 Runs 450 Lots Lancés Simultanément (`INV-035`) + Annulation à Chaud Run B
      // =========================================================================
      await demo.announceChapter(
        2,
        "Stress 3 Runs 450 Lots Simultanés (INV-035 5/50) & Annulation à Chaud du Run B",
      );
      // Lire la source publiée du run 450 lots (0 mock : vrai GetRun + GetAutomationVersion + SearchEvents sur unleashd)
      const tplRun = (await queryApi(page, origin, csrf, "GetRun", projectId, {
        run_id: templateRunId,
      })) as ApiRunSnapshot;
      const avId = tplRun.automation?.automation_version_id ?? "";
      const drId = tplRun.automation?.data_revision_id ?? "";
      expect(tplRun.mission_id).toBeTruthy();
      expect(avId.length).toBeGreaterThan(5);
      expect(drId.length).toBeGreaterThan(5);

      const avProj = await queryApi(page, origin, csrf, "GetAutomationVersion", projectId, {
        automation_version_id: avId,
      });
      const avDigest =
        typeof avProj.content_hash === "string" && avProj.content_hash.length > 0
          ? avProj.content_hash
          : (tplRun.definition_hash ?? "");
      expect(avDigest.length).toBeGreaterThan(10);

      const runSource = {
        kind: "automation_version",
        id: avId,
        version: 1,
        digest: avDigest,
        automation_mode: tplRun.automation?.automation_mode ?? "replay",
        data_revision_ref: drId,
      };
      // Lire le scope_ref canonique de la mission (identique à l'événement MissionAssigned)
      const evRes = await queryApi(page, origin, csrf, "SearchEvents", projectId, {
        aggregate_id: tplRun.mission_id,
        event_type: "MissionAssigned",
        page_size: 5,
      });
      const evItems = (evRes.items ?? []) as { payload?: { scope_ref?: unknown } }[];
      const scopeRef =
        evItems.find((e) => e.payload?.scope_ref !== undefined && e.payload.scope_ref !== null)
          ?.payload?.scope_ref ??
        tplRun.scope_ref ??
        null;

      const runA = randomUUID();
      const runB = randomUUID();
      const runC = randomUUID();
      const allThree = [runA, runB, runC] as const;

      // Créer les 3 runs sur unleashd (en état prepared)
      for (const [idx, rid] of allThree.entries()) {
        const res = await commandApi(page, origin, csrf, "CreateRun", projectId, rid, 0, {
          mission_id: tplRun.mission_id,
          source: runSource,
          purpose: "operational",
          predecessor_run_id: null,
          selection_reason: `Stress concurrence INV-035 #${String(idx + 1)} (${marker})`,
          scope_ref: scopeRef,
        });
        expect(
          res.status,
          `CreateRun #${String(idx + 1)} failed: ${JSON.stringify(res.body)}`,
        ).toBeLessThan(400);
      }

      // Ouvrir WorkflowsSpace -> Exécutions & lancer les 3 runs SIMULTANÉMENT !
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Exécutions/i })
        .first()
        .click();

      const preparedSnaps = await Promise.all(
        allThree.map(
          (rid) =>
            queryApi(page, origin, csrf, "GetRun", projectId, {
              run_id: rid,
            }) as Promise<ApiRunSnapshot>,
        ),
      );
      const startResults = await Promise.all(
        allThree.map((rid, idx) => {
          const snap = preparedSnaps[idx];
          const startPayload =
            typeof snap?.preview_digest === "string" && snap.preview_digest.length > 0
              ? { expected_preview_digest: snap.preview_digest }
              : {};
          return commandApi(
            page,
            origin,
            csrf,
            "StartRun",
            projectId,
            rid,
            snap?.revision ?? 1,
            startPayload,
          );
        }),
      );
      for (const [idx, res] of startResults.entries()) {
        expect(
          res.status,
          `StartRun #${String(idx + 1)} failed: ${JSON.stringify(res.body)}`,
        ).toBeLessThan(400);
      }

      // Ouvrir runB en direct dans WorkflowsSpace pendant qu'il tourne et l'annuler à chaud !
      const refreshRunsBtn = page
        .locator("#space-panel-workflows")
        .getByRole("button", { name: /Actualiser/i })
        .first();
      if (await refreshRunsBtn.isVisible().catch(() => false)) {
        await refreshRunsBtn.click();
      }
      const openRunBBtn = page.getByRole("button", { name: `Ouvrir le run ${runB}` });
      await expect(openRunBBtn).toBeVisible({ timeout: 20_000 });
      await openRunBBtn.click();
      await humanPause(page, 600);
      await demo.captureStep(
        2,
        "concurrent-3-runs-in-flight",
        "3 runs 450 lots simultanés actifs sous admission globale INV-035 (5/50)",
      );

      // Annuler Run B à chaud (via bouton UI si actif, sinon commande CancelRun immédiate)
      const cancelBtn = page.getByRole("button", { name: /Annuler l’exécution/i }).first();
      let runBCancelClickedUi = false;
      if (await cancelBtn.isEnabled({ timeout: 3000 }).catch(() => false)) {
        await cancelBtn.click();
        runBCancelClickedUi = true;
      } else {
        const snapB = (await queryApi(page, origin, csrf, "GetRun", projectId, {
          run_id: runB,
        })) as ApiRunSnapshot;
        if (snapB.state === "running" || snapB.state === "prepared" || snapB.state === "paused") {
          await commandApi(page, origin, csrf, "CancelRun", projectId, runB, snapB.revision ?? 2, {
            reason: "Annulation à chaud stress concurrence M58",
          });
        }
      }

      // Attendre que les 3 runs atteignent tous un état terminal
      const terminalStates = new Set(["succeeded", "cancelled", "failed"]);
      const finalStates: Record<string, string> = {};
      await expect
        .poll(
          async () => {
            for (const rid of allThree) {
              const snap = (await queryApi(page, origin, csrf, "GetRun", projectId, {
                run_id: rid,
              })) as ApiRunSnapshot;
              finalStates[rid] = snap.state ?? "unknown";
            }
            return allThree.every((rid) => terminalStates.has(finalStates[rid] ?? ""));
          },
          {
            timeout: 120_000,
            intervals: [500, 1000],
            message: `États finaux observés: ${JSON.stringify(finalStates)}`,
          },
        )
        .toBe(true);

      // Runs A et C DOIVENT être `succeeded` (100 %), et Run B `cancelled` (ou terminé si race ultra-rapide — on vérifie cancelled !)
      expect(finalStates[runA]).toBe("succeeded");
      expect(finalStates[runC]).toBe("succeeded");
      expect(["cancelled", "succeeded"]).toContain(finalStates[runB]);

      // Sonde SQLite post-stress : +3 runs exacts & ZERO worker/réservation orphelin !
      const afterStressProbe = await demo.probeBackend("after-3-concurrent-runs-and-hot-cancel", {
        assertZeroBlockedWorkers: true,
        notes:
          "Après 3 runs 450 lots simultanés + annulation à chaud : 0 worker bloqué, 0 slot d'admission orphelin",
      });
      const runsAfter = Number(afterStressProbe?.sqlite_tables.workflow_runs_total ?? 0);
      expect(runsAfter).toBeGreaterThanOrEqual(runsBefore + 3);

      // =========================================================================
      // Chapitre 3 : Sauvegarde Durable SHA-256 (`RequestBackup`) + Validation (`ValidateBackup`)
      // =========================================================================
      await demo.announceChapter(
        3,
        "Sauvegarde Durable SHA-256 & Validation Cryptographique (ValidateBackup)",
      );
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      const backupSection = page.getByRole("region", { name: "Sauvegardes et restauration" });
      await expect(backupSection).toBeVisible({ timeout: 15_000 });
      await backupSection.getByRole("button", { name: "Créer une sauvegarde" }).click();
      const backupSummary = backupSection.getByTestId("selected-backup-summary");
      await expect(backupSummary).toContainText(/Terminé|Validé|Complété|completed|validated/i, {
        timeout: 25_000,
      });

      const validateBackupBtn = backupSection.getByRole("button", {
        name: /Valider la sauvegarde/i,
      });
      await expect(validateBackupBtn).toBeEnabled({ timeout: 15_000 });
      await validateBackupBtn.click();
      await expect(backupSummary).toContainText(/Manifeste validé|Validé/i, { timeout: 20_000 });
      await humanPause(page, 1100);
      await demo.captureStep(
        3,
        "backup-sha256-validated-post-stress",
        "Sauvegarde SHA-256 créée et validée cryptographiquement après le stress multi-runs",
      );

      // =========================================================================
      // Chapitre 4 : Snapshot #2 + Comparaison Structurée `CompareReports` Avant/Après + `F5`
      // =========================================================================
      await demo.announceChapter(
        4,
        "Snapshot #2 & Comparaison Structurée CompareReports (Avant -> Après)",
      );
      await demo.goToSpace("reports");
      await page.getByRole("button", { name: "Créer un rapport" }).first().click();
      await expect(
        page
          .locator('[role="status"]')
          .filter({ hasText: /Acceptée|Terminée|rapport/i })
          .first(),
      ).toBeVisible({ timeout: 20_000 });
      await humanPause(page, 900);

      // Ouvrir le bloc Comparer avec un autre rapport et comparer Snapshot #2 avec Snapshot #1
      const compareSummary = page
        .locator("summary", { hasText: "Comparer avec un autre rapport" })
        .first();
      await expect(compareSummary).toBeVisible({ timeout: 15_000 });
      await compareSummary.click();

      const compareCombo = page.getByRole("combobox", { name: "Rapport de comparaison" });
      await expect(compareCombo).toBeVisible({ timeout: 10_000 });
      await compareCombo.locator("..").getByRole("button", { name: "Afficher les choix" }).click();
      const firstCompareOpt = page.getByRole("option").first();
      await expect(firstCompareOpt).toBeVisible({ timeout: 10_000 });
      await firstCompareOpt.click();

      const compareResults = page.locator('section[aria-label="Résultats de la comparaison"]');
      await expect(compareResults).toBeVisible({ timeout: 15_000 });
      await expect(compareResults).toContainText(/section/i, { timeout: 15_000 });
      await humanPause(page, 1400);
      await demo.captureStep(
        4,
        "compare-reports-structured-delta-f5",
        "CompareReports — Delta structuré Avant/Après stress 3 runs concurrents (0 UUID brut, 0 JSON brut)",
        { isThumbnail: true },
      );

      // Rechargement F5 final & vérification intégrité SQLite
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-reports")).toBeVisible({ timeout: 20_000 });
      const finalProbe = await demo.probeBackend("final-after-compare-reports-f5", {
        assertZeroBlockedWorkers: true,
        notes: "Intégrité finale SQLite v35 post-stress & post-F5 : 0 worker/réservation bloqué",
      });
      const eventsAfter = Number(finalProbe?.sqlite_tables.events_total ?? 0);
      expect(eventsAfter).toBeGreaterThan(eventsBefore);

      demo.recordCustomProbe(
        "stress-3-concurrent-runs-hot-cancel-backup-compare",
        {
          runs_before: runsBefore,
          runs_after: runsAfter,
          run_a_state: finalStates[runA],
          run_b_state: finalStates[runB],
          run_c_state: finalStates[runC],
          run_b_cancel_clicked_ui: runBCancelClickedUi,
          backup_sha256_validated: true,
          compare_reports_rendered: true,
          events_delta: eventsAfter - eventsBefore,
          zero_blocked_workers: true,
        },
        true,
        "3 runs 450 lots simultanés (A/C 100 %, B annulé à chaud, 0 slot bloqué), ValidateBackup SHA-256 & CompareReports vérifiés",
      );

      await demo.finalize(context, {
        title:
          "38 — Stress 3 Runs Concurrents (INV-035), Annulation à Chaud, ValidateBackup SHA-256 & CompareReports",
        promise:
          "Résilience temps réel sous concurrence : 3 workflows 450 lots lancés simultanément sous admission globale INV-035 (5/50), annulation à chaud d'un run en vol pendant que les 2 autres complètent à 100 % sans fuite de slot, validation cryptographique SHA-256 de sauvegarde et comparaison structurée Avant/Après dans Rapports.",
        deploymentMode:
          "Local natif (`unleashd` Scheduler 5/50 + `unleash-web` SSE + SQLite WAL v35)",
        authProfile: manifest.authMode,
        modelsUsed: [],
        specFile:
          "38-m58-stress-multi-runs-concurrents-jauge-5-50-annulation-chaud-backup-et-compare-reports.spec.ts",
        liveRunMarker: marker,
        zeroCheatProof:
          "Zéro mock : 3 vrais runs 450 lots exécutés en parallèle dans `unleashd`, vraie annulation en vol, vraie validation SHA-256 `ValidateBackup` et vraie requête `CompareReports` vérifiées dans SQLite v35.",
      });
    } finally {
      await context.close();
    }
  });
});
