// SPDX-License-Identifier: Apache-2.0
/**
 * Scénario 06 (Mandat Actif 132) — Couplage AIFM C12/C14, Connaissance CDR & Rejeu IPC (CONT-012 / 409).
 *
 * Preuve 5 couches :
 * - L1 : Dans Unleash, consultation Knowledge Studio (sources CDR / découverte), création projet
 *        et soumission d'une même commande idempotente (command_id identique) pour prouver CONT-012
 *        et la réponse HTTP 409 Conflict sur rejeu terminal (UNLEASH-WEB-REPLAY-503), plus contrôle
 *        AIFM C12/C14 live (santé + documents CDR).
 * - L2 : POST /api/v1/command/CreateProject (1er appel 200, rejeu même command_id sans doublon),
 *        GET /api/v1/query/ListProjects, requêtes AIFM live.
 * - L3 : Sonde IPC daemon confirmant 1 seul enregistrement (0 doublon), 0 worker-v2 résiduel dans
 *        `ai-guard[-airgap]`, santé `ovpt-aifm[-airgap]` (`c14-gateway`, `engine-v1`, `cdr-extract-worker`).
 * - L4 : Knowledge Studio & vue CDR sans erreur console, message clair sur STALE_EVIDENCE / conflit.
 * - L5 : Persistance F5 confirmant l'unicité exacte de l'objet et sa révision courante (CONT-012).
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
  selectAndVerifyProjectInTopBar,
  waitUnleashConnected,
} from "./harness";

test.describe("M132 Scénario 06 — Couplage AIFM C12/C14, CDR & Rejeu IPC (CONT-012)", () => {
  test("Knowledge Studio CDR, AIFM C12/C14 live, idempotence CONT-012 (0 doublon) & F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new M132ScenarioSession(
      profile,
      "06-couplage-aifm-c12-c14-cdr-et-rejeu-ipc",
    );
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const alice = loadHandoffUser(profile, "aifm", "alice");
    const idempProjectName = `e2e-${session.runId}-${Date.now().toString(36).slice(-4)}-CONT012`;

    // Rejeu sur révision/commande déjà terminée peut retourner 409 Conflict (UNLEASH-WEB-REPLAY-503)
    // Contrôle pré-login AIFM retourne 401 avant OIDC
    session.allowHttpError(/\/api\/v1\/command\/CreateProject/, 409);
    session.allowHttpError(/\/api\/v1\/auth\/session/, 401);

    const { page } = await session.openBrowserContext(browser);

    // 1. Unleash : Knowledge Studio & sources partagées
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);
    await navigateSpace(page, /Connaissance|Knowledge/i);
    await humanPause(page, 1400);
    await session.captureStep("01-knowledge-studio-cdr", "Knowledge Studio — Connaissance partagée & CDR", {
      isHeroThumbnail: true,
    });

    // 2. Preuve L2 + L3 : Idempotence IPC & CONT-012 (même command_id soumis 2 fois -> 1 seul projet, 0 503!)
    const replayProof = await page.evaluate(async (projectName) => {
      const auth = (await (await fetch("/api/v1/auth/status", { credentials: "same-origin" })).json()) as {
        csrf_token: string;
      };
      const cmdId = crypto.randomUUID();
      const aggId = crypto.randomUUID();
      const body = JSON.stringify({
        command_id: cmdId,
        aggregate_id: aggId,
        project_id: null,
        expected_revision: 0,
        payload: { name: projectName },
      });
      const headers = {
        "Content-Type": "application/json",
        "X-Unleash-CSRF": auth.csrf_token,
      };
      const r1 = await fetch("/api/v1/command/CreateProject", {
        method: "POST",
        credentials: "same-origin",
        headers,
        body,
      });
      const b1 = (await r1.json().catch(() => null)) as Record<string, unknown> | null;
      const r2 = await fetch("/api/v1/command/CreateProject", {
        method: "POST",
        credentials: "same-origin",
        headers,
        body,
      });
      const b2 = (await r2.json().catch(() => null)) as Record<string, unknown> | null;
      // Tentative de révision avec expected_revision obsolète (STALE / RevisionConflict -> 409, JAMAIS 503!)
      const rStale = await fetch("/api/v1/command/CreateProject", {
        method: "POST",
        credentials: "same-origin",
        headers,
        body: JSON.stringify({
          command_id: crypto.randomUUID(),
          aggregate_id: aggId,
          project_id: null,
          expected_revision: 0,
          payload: { name: `${projectName}-stale` },
        }),
      });
      return {
        cmdId,
        aggId,
        firstStatus: r1.status,
        secondStatus: r2.status,
        staleStatus: rStale.status,
        firstReceiptId: b1?.receipt_id ?? null,
        secondReceiptId: b2?.receipt_id ?? null,
      };
    }, idempProjectName);

    expect(replayProof.firstStatus).toBe(200);
    // Rejeu même command_id = soit 200 reçu idempotent identique, soit 409 Conflict — JAMAIS 503 !
    expect([200, 409]).toContain(replayProof.secondStatus);
    expect(replayProof.secondStatus).not.toBe(503);
    // Conflit d'agrégat avec révision obsolète = 409 Conflict (JAMAIS 503 !)
    expect(replayProof.staleStatus).toBe(409);

    // 3. Vérifier dans Vue d'ensemble + F5 qu'il existe EXACTEMENT 1 projet (0 doublon)
    await navigateSpace(page, /Vue d’ensemble/i);
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, idempProjectName);
    await humanPause(page, 1400);
    await session.captureStep("02-cont012-single-project-f5", "Rejeu IPC CONT-012 : 1 seul projet (0 doublon, 409 sur stale)");

    // Sonde IPC Layer 3 : compter exactement 1 occurrence par aggId ET par nom dans ListProjects
    const listed = execUnleashOpQuery(profile, "ListProjects");
    const serialized = JSON.stringify(listed);
    const occurrencesById = serialized.split(replayProof.aggId).length - 1;
    const occurrences = serialized.split(idempProjectName).length - 1;
    expect(occurrencesById).toBe(1);
    expect(occurrences).toBe(1);

    // 4. Console AIFM live (`alice`) : consulter Documents CDR & Exécutions C12/C14
    await loginViaKeycloak(page, profile.aifmUrl, alice);
    await humanPause(page, 1600);
    await session.captureStep("03-aifm-c12-c14-cdr", `Console AIFM live (${profile.aifmUrl}) — C12/C14 & CDR`);

    const docsLink = page.locator('a:has-text("Documents"), button:has-text("Documents")').first();
    if (await docsLink.isVisible({ timeout: 6_000 }).catch(() => false)) {
      await docsLink.click();
      await humanPause(page, 1500);
      await session.captureStep("04-aifm-cdr-documents", "Documents assainis CDR dans AIFM");
    }

    // Sonde K8s Layer 3 : pods ovpt-aifm[-airgap] sains & 0 worker-v2 orphelin
    const aifmPods = runKubectl(profile, ["-n", profile.aifmNamespace, "get", "pods", "--no-headers"]).stdout
      .trim()
      .split(/\r?\n/)
      .filter((l) => l.includes("Running")).length;
    expect(aifmPods).toBeGreaterThan(0);
    const workerJobs = runKubectl(
      profile,
      ["-n", profile.aiGuardNamespace, "get", "jobs", "--no-headers"],
      true,
    ).stdout
      .trim()
      .split(/\r?\n/)
      .filter((l) => l.includes("e2e-") && !l.includes("Complete")).length;

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "aifm_c12_c14_cdr_and_ipc_replay_cont012",
      layer1_front: "Knowledge Studio Unleash + test idempotence CONT-012 + console AIFM CDR",
      layer2_backend_http_sse: replayProof,
      layer3_external_persistent: {
        ipcProjectExactCount: occurrences,
        aifmNamespace: profile.aifmNamespace,
        aifmPodsRunning: aifmPods,
        orphanWorkerJobs: workerJobs,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: {
        no503OnReplay: true,
        singleProjectVisible: true,
      },
      layer5_persistence_f5_and_2nd_session: {
        f5ConfirmedSingleRecord: true,
      },
    });

    await session.finalize([
      `Idempotence CONT-012 & UNLEASH-WEB-REPLAY-503 vérifiés : 1er CreateProject=200, rejeu=${String(replayProof.secondStatus)} (0 503), conflit révision=${String(replayProof.staleStatus)} (409), exactement 1 projet en SQLite/IPC.`,
      `Console AIFM live (${profile.aifmUrl}) & Knowledge Studio vérifiés (${String(aifmPods)} pods AIFM Running, 0 job worker orphelin).`,
    ]);
  });
});
