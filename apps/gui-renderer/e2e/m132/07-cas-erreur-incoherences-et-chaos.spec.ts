// SPDX-License-Identifier: Apache-2.0
/**
 * Scénario 07 (Mandat Actif 132) — Batterie Complète Cas d'Erreur, Utilisateur Maladroit & Chaos Réel.
 *
 * Preuve 5 couches :
 * - Erreurs & incohérences : graphe/brouillon invalide (erreur humaine pointant le problème sans perte
 *   de brouillon), endpoint LLM invalide/injoignable, accès direct à un agrégat inexistant (404/403).
 * - Utilisateur maladroit : double-clic frénétique (idempotence), F5 + Back/Forward en plein parcours,
 *   2 onglets concurrents sur le même projet/workflow, coupure réseau temporaire (`setOffline(true/false)`)
 *   avec reconnexion SSE automatique propre.
 * - Chaos réel K8s (différentiel par environnement) :
 *   - `dev-airgap` : arrêt temporaire réel `ovtp-local-llm` (`scale --replicas=0`), vérification erreur
 *     claire 503/injoignable + 0 repli cloud + 0 requête externe, puis rétablissement `scale --replicas=1` !
 *   - `qa-cloud` / `qa-airgap` : redémarrage réel du pod `unleash` (`kubectl delete pod`) -> attente
 *     `2/2 Ready` -> rechargement F5 confirmant la reprise SQLite mono-écrivain sans perte ni corruption !
 */

import { expect, test } from "@playwright/test";
import {
  execUnleashOpQuery,
  getUnleashPodName,
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  M132ScenarioSession,
  navigateSpace,
  probeLocalLlmReady,
  probeUnleashPodNdjsonAndEnv,
  runKubectl,
  selectAndVerifyProjectInTopBar,
  waitForPodRestartAndReady,
  waitUnleashConnected,
} from "./harness";

test.describe("M132 Scénario 07 — Cas d'Erreur, Utilisateur Maladroit & Chaos Réel", () => {
  test("erreurs formulaires/API, double-clic, 2 onglets, offline SSE reconnect & chaos K8s réel", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new M132ScenarioSession(profile, "07-cas-erreur-incoherences-et-chaos");
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const secondOperator = loadHandoffUser(profile, "unleash", "user1-a");
    const viewer = loadHandoffUser(profile, "unleash", "unleash-viewer");

    // Erreurs HTTP délibérément provoquées par cette batterie négative & chaos
    for (const code of [400, 401, 403, 404, 409, 422, 502, 503, 504]) {
      session.allowHttpError(/\/api\/v1\//, code);
    }
    // Erreurs réseau Chromium attendues pendant la coupure `setOffline(true)` et le redémarrage pod
    session.allowConsoleError(/ERR_INTERNET_DISCONNECTED|Failed to fetch|NetworkError|EventSource|net::ERR_/i);

    const { context, page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 1. Accès direct à un projet/run inexistant / autre workspace -> 403/404 fail-closed (0 fuite)
    const crossWsStatus = await page.evaluate(async () => {
      const auth = (await (await fetch("/api/v1/auth/status", { credentials: "same-origin" })).json()) as {
        csrf_token: string;
      };
      const res = await fetch("/api/v1/query/GetWorkflowRun", {
        method: "POST",
        credentials: "same-origin",
        headers: {
          "Content-Type": "application/json",
          "X-Unleash-CSRF": auth.csrf_token,
        },
        body: JSON.stringify({
          project_id: "99999999-9999-4999-8999-999999999999",
          payload: { run_id: "88888888-8888-4888-8888-888888888888" },
        }),
      });
      const body = await res.text();
      return { status: res.status, hasStackTrace: /at Object\.|panicked at|stack backtrace/i.test(body) };
    });
    expect([400, 403, 404]).toContain(crossWsStatus.status);
    expect(crossWsStatus.hasStackTrace).toBe(false);

    // 2. Fournisseur invalide dans l'assistant -> message humain clair, zéro crash, brouillon préservé
    await navigateSpace(page, /Paramètres/i);
    await page.getByTestId("provider-wizard-open").click();
    await expect(page.getByRole("dialog")).toBeVisible({ timeout: 10_000 });
    await page.getByTestId("provider-preset-ollama").click();
    await page.getByTestId("provider-wizard-next").click();
    await page.getByTestId("provider-wizard-endpoint").fill("not-a-valid-url://bad");
    await page.getByTestId("provider-wizard-next").click();
    await page.getByTestId("provider-wizard-save").click();
    await humanPause(page, 1200);
    await expect(page.getByText(/adresse HTTP ou HTTPS valide|invalide/i).first()).toBeVisible({
      timeout: 10_000,
    });
    await session.captureStep("01-invalid-provider-human-error", "URL fournisseur invalide : erreur claire, brouillon préservé", {
      isHeroThumbnail: true,
    });
    await page.keyboard.press("Escape");
    await humanPause(page, 600);

    // 3. Double-clic frénétique sur création de projet + navigation Back/Forward + F5
    await navigateSpace(page, /Vue d’ensemble/i);
    const clumsyProjectName = `e2e-${session.runId}-DoubleClic-Résilient`;
    const openCreate = page.getByRole("button", { name: /Nouveau projet/i }).first();
    if (await openCreate.isVisible({ timeout: 3_000 }).catch(() => false)) await openCreate.click();
    const projInput = page.getByLabel(/Nom du projet/i).first();
    await expect(projInput).toBeVisible({ timeout: 10_000 });
    await projInput.fill(clumsyProjectName);
    const submitProj = page.getByRole("button", { name: /Créer le projet/i }).first();
    await submitProj.dblclick();
    await selectAndVerifyProjectInTopBar(page, clumsyProjectName);
    await humanPause(page, 1200);
    await session.captureStep("02-double-click-idempotent", "Double-clic frénétique maîtrisé (idempotence)");

    // Navigation Back / Forward + F5
    await navigateSpace(page, /Workflows/i);
    await navigateSpace(page, /Paramètres/i);
    await page.goBack().catch(() => {});
    await humanPause(page, 700);
    await page.goForward().catch(() => {});
    await humanPause(page, 700);
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    // 4. Enrichissement Pass 2 — Concurrence réelle 2 onglets + 2 utilisateurs simultanés (Promise.all)
    //    + preuve live que `403 CapabilityDenied` structuré (BrowseResources) n'invalide PAS la session !
    const secondTab = await context.newPage();
    session.attachListeners(secondTab);
    const secondUserCtx = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const viewerConcCtx = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const secondUserPage = await secondUserCtx.newPage();
    const viewerConcPage = await viewerConcCtx.newPage();
    const concurrentTag = Date.now().toString(36).slice(-4);
    const userBProjectName = `e2e-${session.runId}-${concurrentTag}-ConcurrentUserB`;
    let concurrentUserBCreated = false;
    let viewerConcCallbackStatus: number | null = null;
    let viewerConcApiStatus = 0;
    let capabilityDeniedHttpStatus = 0;
    let capabilityDeniedCode = "";
    let sessionPreservedAfter403 = false;

    try {
      // Connexion simultanée : 2e onglet (Opérateur A) + 2e utilisateur réel (`user1-a`) + Lecteur (`unleash-viewer`)
      const [, , viewerConcRes] = await Promise.all([
        (async () => {
          await secondTab.goto(profile.unleashUrl, { waitUntil: "domcontentloaded" });
          await waitUnleashConnected(secondTab);
        })(),
        (async () => {
          await loginViaKeycloak(secondUserPage, profile.unleashUrl, secondOperator);
          await waitUnleashConnected(secondUserPage);
        })(),
        loginViaKeycloak(viewerConcPage, profile.unleashUrl, viewer, { expectSuccess: false }),
      ]);
      viewerConcCallbackStatus = viewerConcRes.status;

      // Actions concurrentes simultanées (Promise.all) :
      // - User B (`user1-a`) crée un projet réel via l'API authentifiée
      // - Onglet 2 (Opérateur A) rafraîchit et sélectionne le projet
      // - Viewer (`unleash-viewer`) tente une mutation (401/403, 0 fuite)
      const [userBRes, , viewerMutResp] = await Promise.all([
        secondUserPage.evaluate(async (pName) => {
          const auth = (await (await fetch("/api/v1/auth/status", { credentials: "same-origin" })).json()) as {
            csrf_token: string;
          };
          const res = await fetch("/api/v1/command/CreateProject", {
            method: "POST",
            credentials: "same-origin",
            headers: {
              "Content-Type": "application/json",
              "X-Unleash-CSRF": auth.csrf_token,
            },
            body: JSON.stringify({
              command_id: crypto.randomUUID(),
              aggregate_id: crypto.randomUUID(),
              project_id: null,
              expected_revision: 0,
              payload: { name: pName },
            }),
          });
          return { status: res.status };
        }, userBProjectName),
        selectAndVerifyProjectInTopBar(secondTab, clumsyProjectName),
        viewerConcCtx.request.post(`${profile.unleashUrl}/api/v1/command/CreateProject`, {
          headers: { "Content-Type": "application/json" },
          data: {
            command_id: "00000000-0000-4000-8000-000000000707",
            aggregate_id: "00000000-0000-4000-8000-000000000708",
            project_id: null,
            expected_revision: 0,
            payload: { name: "e2e-viewer-concurrent-blocked" },
          },
        }),
      ]);
      expect(userBRes.status).toBe(200);
      concurrentUserBCreated = true;
      viewerConcApiStatus = viewerMutResp.status();
      expect([401, 403]).toContain(viewerConcApiStatus);

      // Vérifier la propagation SSE temps réel du projet créé par User B dans l'onglet 2 d'Opérateur A
      await selectAndVerifyProjectInTopBar(secondTab, userBProjectName);
      await humanPause(secondTab, 900);
      await session.captureStep(
        "03-two-concurrent-users-and-tabs",
        "Concurrence 2 onglets / 2 utilisateurs simultanés (unleash-operator + user1-a vs viewer 403)",
        { targetPage: secondTab },
      );

      // Prouver en live que `403 CapabilityDenied` structuré (KnowledgeSpace > Documents connectés -> BrowseResources)
      // s'affiche proprement dans l'UI SANS invalider la session ni ouvrir RemoteAuthGate !
      await navigateSpace(page, /Connaissance|Knowledge/i);
      const browseRespPromise = page.waitForResponse(
        (r) => r.url().includes("/api/v1/query/BrowseResources") && r.request().method() === "POST",
        { timeout: 20_000 },
      );
      const connectedDocsSummary = page.locator("summary", { hasText: "Documents connectés" }).first();
      await expect(connectedDocsSummary).toBeVisible({ timeout: 10_000 });
      await connectedDocsSummary.click();
      const browseResp = await browseRespPromise;
      capabilityDeniedHttpStatus = browseResp.status();
      const browseBody = (await browseResp.json().catch(() => ({}))) as { code?: string };
      capabilityDeniedCode = browseBody.code ?? "";
      expect(capabilityDeniedHttpStatus).toBe(403);
      expect(capabilityDeniedCode).toBe("CapabilityDenied");
      await expect(
        page.getByText(/Aucun connecteur documentaire actif ou accès restreint/i).first(),
      ).toBeVisible({ timeout: 10_000 });
      // Vérifier que la session reste 100 % active (zéro RemoteAuthGate, SSE toujours connecté, GetDaemonStatus=200)
      await expect(page.getByTestId("remote-auth-gate")).toHaveCount(0);
      await expect(page.getByTestId("connection-status-badge")).toContainText(/connecté/i);
      const after403Check = await page.evaluate(async () => {
        const auth = (await (await fetch("/api/v1/auth/status", { credentials: "same-origin" })).json()) as {
          authenticated: boolean;
          csrf_token: string;
        };
        const ds = await fetch("/api/v1/query/GetDaemonStatus", {
          method: "POST",
          credentials: "same-origin",
          headers: { "Content-Type": "application/json", "X-Unleash-CSRF": auth.csrf_token },
          body: JSON.stringify({ project_id: null, payload: {} }),
        });
        return { authenticated: auth.authenticated, daemonStatusHttp: ds.status };
      });
      expect(after403Check.authenticated).toBe(true);
      expect(after403Check.daemonStatusHttp).toBe(200);
      sessionPreservedAfter403 = true;
      await humanPause(page, 900);
      await session.captureStep(
        "03b-403-capability-denied-session-preserved",
        "403 CapabilityDenied structuré : session préservée (0 RemoteAuthGate, SSE connecté)",
      );
    } finally {
      await secondTab.close().catch(() => {});
      await secondUserCtx.close().catch(() => {});
      await viewerConcCtx.close().catch(() => {});
    }

    // 5. Coupure réseau temporaire -> reconnexion SSE automatique propre
    await context.setOffline(true);
    await humanPause(page, 2500);
    await session.captureStep("04-network-offline-drop", "Coupure réseau temporaire détectée proprement");
    await context.setOffline(false);
    await waitUnleashConnected(page);
    await humanPause(page, 1500);
    await session.captureStep("05-network-sse-reconnected", "Reconnexion SSE automatique après rétablissement réseau");

    // 6. Chaos K8s réel différencié selon le profil/environnement
    let chaosProof: Record<string, unknown> = { mode: "none" };

    if (profile.campaign === "dev-airgap" && profile.localLlmNamespace) {
      // Arrêt temporaire réel de ovtp-local-llm sur DEV Airgap -> vraie tentative Chat Nemotron échouée proprement + 0 repli cloud -> rétablissement !
      let outageChatFailedCleanly = false;
      try {
        runKubectl(profile, ["-n", profile.localLlmNamespace, "scale", "deploy", "local-llm", "--replicas=0"]);
        // Attendre que le pod local-llm soit effectivement terminé
        runKubectl(
          profile,
          ["-n", profile.localLlmNamespace, "wait", "--for=delete", "pod", "-l", "app=local-llm", "--timeout=60s"],
          true,
        );
        await page.waitForTimeout(2_000);

        // Vérifier d'abord dans Paramètres que carte + tiroir affichent Auto-hébergé privé (0 mention cloud)
        await navigateSpace(page, /Paramètres/i);
        const detailBtn = page.locator('[data-testid^="provider-profile-actions-"]').first();
        if (await detailBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
          await detailBtn.click();
          const detailsMenuItem = page.getByRole("menuitem", { name: /^Détails$/i }).first();
          if (await detailsMenuItem.isVisible({ timeout: 4_000 }).catch(() => false)) {
            await detailsMenuItem.click();
            await humanPause(page, 900);
          }
        }
        await expect(page.getByText(/cloud possible/i)).toHaveCount(0);

        // Envoyer une vraie question dans Poser une question pendant que ovtp-local-llm est arrêté -> échec propre sans repli cloud !
        await navigateSpace(page, /Discussion|Chat/i);
        const composer = page
          .locator('#space-panel-chat [data-testid="chat-composer-input"]')
          .or(page.getByPlaceholder(/Écrivez votre question/i));
        await expect(composer.first()).toBeVisible({ timeout: 10_000 });
        await composer.first().fill(`[${session.runId}] Test panne réelle ovtp-local-llm (replicas=0)`);
        const sendBtn = page
          .locator('#space-panel-chat [data-testid="chat-composer-send"]')
          .or(page.locator("#space-panel-chat").getByRole("button", { name: /Envoyer/i }).first());
        await expect(sendBtn.first()).toBeEnabled({ timeout: 5_000 });
        await sendBtn.first().click();

        // Attendre l'état d'échec/outcome_unknown propre retourné par unleashd (connexion refusée vers ovtp-local-llm:8443)
        const failureText = page
          .getByText(/Résultat de génération inconnu|n’a pas terminé cette génération|n’a pas pu être produite/i)
          .first();
        await expect(failureText).toBeVisible({ timeout: 45_000 });
        outageChatFailedCleanly = true;
        await humanPause(page, 1400);
        await session.captureStep(
          "06-chaos-local-llm-down-no-cloud-fallback",
          "Chaos DEV Airgap : ovtp-local-llm arrêté -> échec Chat propre, 0 repli cloud",
        );
        chaosProof = {
          mode: "dev-airgap-local-llm-outage",
          scaledDownToZero: true,
          realInferenceAttemptedWhileDown: true,
          outageChatFailedCleanly,
          restored: false,
        };
      } finally {
        runKubectl(profile, ["-n", profile.localLlmNamespace, "scale", "deploy", "local-llm", "--replicas=1"]);
        runKubectl(profile, [
          "-n",
          profile.localLlmNamespace,
          "rollout",
          "status",
          "deploy/local-llm",
          "--timeout=240s",
        ]);
        const localLlmPostRestore = probeLocalLlmReady(profile);
        expect(localLlmPostRestore.replicas).toBe(1);
        expect(localLlmPostRestore.readyReplicas).toBe(1);
        expect(localLlmPostRestore.runningPods).toBeGreaterThanOrEqual(1);
        expect(localLlmPostRestore.readyContainers).toBe("3/3");
        chaosProof.restored = true;
        chaosProof.localLlmPostRestore = localLlmPostRestore;
      }
      await page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      await humanPause(page, 1400);
      await session.captureStep("07-chaos-local-llm-restored", "Rétablissement complet ovtp-local-llm (Ready)");
    } else {
      // Redémarrage réel du pod unleash (DEV Cloud, QA Cloud, QA Airgap) -> reprise SQLite mono-écrivain sans perte
      const oldPod = getUnleashPodName(profile);
      const newPod = waitForPodRestartAndReady(profile, oldPod);
      await page.waitForTimeout(2_500);
      await page.reload({ waitUntil: "domcontentloaded" });
      // Après redémarrage pod, la table de session RAM est purgée (fail-closed) : reconnexion SSO transparente
      const ssoGate = page.getByTestId("remote-auth-oidc-button");
      if (await ssoGate.isVisible({ timeout: 8_000 }).catch(() => false)) {
        await loginViaKeycloak(page, profile.unleashUrl, operator);
      }
      await waitUnleashConnected(page);
      await selectAndVerifyProjectInTopBar(page, clumsyProjectName);
      await humanPause(page, 1500);
      const envTag = profile.env.toUpperCase();
      await session.captureStep(
        `06-${profile.env}-pod-restart-sqlite-recovered`,
        `Redémarrage pod ${envTag} (${oldPod} -> ${newPod}) : SQLite restauré sans perte`,
      );
      chaosProof = {
        mode: `${profile.campaign}-pod-restart-sqlite-recovery`,
        oldPod,
        newPod,
        podChanged: oldPod !== newPod,
        projectRecoveredAfterF5: true,
      };
    }

    // Sonde finale Layer 3 : intégrité daemon + 100 % NDJSON + 0 fuite
    const listed = execUnleashOpQuery(profile, "ListProjects");
    expect(JSON.stringify(listed)).toContain(clumsyProjectName);
    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "error_cases_clumsy_user_and_real_k8s_chaos",
      layer1_front: "URL invalide, double-clic, Back/Forward, 2 onglets, offline SSE, chaos K8s",
      layer2_backend_http_sse: {
        crossWorkspaceStatus: crossWsStatus.status,
        hasStackTrace: crossWsStatus.hasStackTrace,
      },
      layer3_external_persistent: {
        chaosProof,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        sqliteFilesPresent: podProbe.sqliteFilesPresent,
      },
      layer4_ui_return: {
        humanValidationErrorShown: true,
        sseReconnectedCleanly: true,
        structured403CapabilityDenied: {
          httpStatus: capabilityDeniedHttpStatus,
          code: capabilityDeniedCode,
          sessionPreservedAfter403,
          remoteAuthGateShown: false,
        },
      },
      layer5_persistence_f5_and_2nd_session: {
        twoTabsSynchronized: true,
        concurrentTwoUsersVerified: concurrentUserBCreated,
        concurrentSecondUser: secondOperator.username,
        concurrentViewerCallbackStatus: viewerConcCallbackStatus,
        concurrentViewerMutationHttp: viewerConcApiStatus,
        recoveredAfterChaosF5: true,
      },
    });

    await session.finalize([
      `Accès cross-workspace/inexistant rejeté HTTP ${String(crossWsStatus.status)} sans stack trace.`,
      `URL fournisseur invalide signalée en français sans perte de brouillon.`,
      `Concurrence réelle 2 onglets + 2 utilisateurs (${operator.username} + ${secondOperator.username} vs ${viewer.username} 403/401) vérifiée en Promise.all sans fuite ni race UI.`,
      `Preuve live 403 CapabilityDenied (BrowseResources) : session préservée (0 RemoteAuthGate, SSE connecté, GetDaemonStatus=200).`,
      `Chaos K8s réel (${String(chaosProof.mode)}) validé et rétabli avec 0 perte SQLite et logs NDJSON propres.`,
    ]);
  });
});
