// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Chaos K8s Réel Différentiel :
 * - `dev-cloud` / `qa-cloud` / `qa-airgap` : suppression Pod Unleash (`kubectl delete pod`) ->
 *   reprise 2/2 Ready -> F5 SQLite intact sans perte.
 * - `dev-airgap` (DÉTENTEUR 3 EXCLUSIF MUTEX `ovtp-local-llm`) : `scale 0 -> 1` réel sur
 *   `ovtp-local-llm`, preuve d'échec Chat propre sans repli Cloud (0 requête externe), puis
 *   RESTAURATION OBLIGATOIRE & VÉRIFICATION `3/3 Running` (`1/1 Ready`).
 * Sortie : <env>/chaos/pod-recovery-or-mutex-local-llm-scale-0-1.mp4
 */

import { expect, test } from "@playwright/test";
import {
  execUnleashOpQuery,
  getUnleashPodName,
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  Pass3AtomicSession,
  probeLocalLlmReady,
  probeUnleashPodNdjsonAndEnv,
  runKubectl,
  selectAndVerifyProjectInTopBar,
  waitForPodRestartAndReady,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 3 — Chaos K8s Réel & Mutex ovtp-local-llm (dev-airgap)", () => {
  test("pod recovery SQLite RWO (cloud/qa-airgap) OU Mutex ovtp-local-llm scale 0->1 + restore 3/3 (dev-airgap)", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "chaos",
      actionSlug: "pod-recovery-or-mutex-local-llm-scale-0-1",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const markerProject = `e2e-${session.runId}-ChaosMarker-${Date.now().toString(36).slice(-4)}`;

    for (const code of [400, 401, 403, 502, 503, 504]) {
      session.allowHttpError(/\/api\/v1\//, code);
    }
    session.allowConsoleError(/Failed to fetch|NetworkError|EventSource|net::ERR_/i);

    const { page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // Créer un projet témoin persisté en SQLite avant le chaos
    const openBtn = page.getByRole("button", { name: /^Nouveau projet$/i }).first();
    if (await openBtn.isVisible({ timeout: 3_000 }).catch(() => false)) await openBtn.click();
    await page
      .getByLabel(/Nom du projet/i)
      .first()
      .fill(markerProject);
    await page
      .getByRole("button", { name: /Créer le projet/i })
      .first()
      .click();
    await selectAndVerifyProjectInTopBar(page, markerProject);

    let chaosProof: Record<string, unknown> = {};

    if (profile.campaign === "dev-airgap" && profile.localLlmNamespace) {
      // DÉTENTEUR 3 EXCLUSIF MUTEX ovtp-local-llm (dev-airgap uniquement)
      let outageChatFailedCleanly = false;
      try {
        runKubectl(profile, [
          "-n",
          profile.localLlmNamespace,
          "scale",
          "deploy",
          "local-llm",
          "--replicas=0",
        ]);
        runKubectl(
          profile,
          [
            "-n",
            profile.localLlmNamespace,
            "wait",
            "--for=delete",
            "pod",
            "-l",
            "app=local-llm",
            "--timeout=60s",
          ],
          true,
        );
        await page.waitForTimeout(2_000);

        await navigateSpace(page, /Poser une question|Discussion|Chat/i);
        const composer = page.getByTestId("chat-composer-input").first();
        await expect(composer).toBeVisible({ timeout: 10_000 });
        await composer.fill(
          `[${session.runId}] Test panne Mutex ovtp-local-llm scale=0 (0 repli cloud)`,
        );
        await page.getByTestId("chat-composer-send").first().click();

        const failureText = page
          .getByText(
            /Résultat de génération inconnu|n’a pas terminé cette génération|n’a pas pu être produite/i,
          )
          .first();
        await expect(failureText).toBeVisible({ timeout: 45_000 });
        outageChatFailedCleanly = true;
        await humanPause(page, 1000);
        await session.captureStep(
          "01-mutex-local-llm-down-no-cloud",
          "Mutex ovtp-local-llm (dev-airgap) scale=0 : échec propre sans repli Cloud",
          { isHeroThumbnail: true },
        );
        chaosProof = {
          mode: "dev-airgap-mutex-local-llm-scale-0-1",
          outageChatFailedCleanly,
          restored: false,
        };
      } finally {
        // RESTAURATION OBLIGATOIRE 3/3 Running (1/1 Ready)
        runKubectl(profile, [
          "-n",
          profile.localLlmNamespace,
          "scale",
          "deploy",
          "local-llm",
          "--replicas=1",
        ]);
        runKubectl(profile, [
          "-n",
          profile.localLlmNamespace,
          "rollout",
          "status",
          "deploy/local-llm",
          "--timeout=240s",
        ]);
        const postRestore = probeLocalLlmReady(profile);
        expect(postRestore.replicas).toBe(1);
        expect(postRestore.readyReplicas).toBe(1);
        expect(postRestore.runningPods).toBeGreaterThanOrEqual(1);
        expect(postRestore.readyContainers).toBe("3/3");
        chaosProof.restored = true;
        chaosProof.localLlmPostRestore = postRestore;
      }

      await page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      await session.captureStep(
        "02-mutex-local-llm-restored-3-of-3",
        "Restauration complète ovtp-local-llm (3/3 Ready)",
      );
    } else {
      // Laisser la synchronisation SQLite périodique (3s) publier au moins une génération NFS avant kill.
      await page.waitForTimeout(5_000);
      // Redémarrage réel du pod unleash (dev-cloud, qa-cloud, qa-airgap) -> reprise SQLite mono-écrivain sans perte
      const oldPod = getUnleashPodName(profile);
      const newPod = waitForPodRestartAndReady(profile, oldPod);
      await page.waitForTimeout(2_000);
      await page.reload({ waitUntil: "domcontentloaded" });
      const ssoGate = page.getByTestId("remote-auth-oidc-button");
      if (await ssoGate.isVisible({ timeout: 8_000 }).catch(() => false)) {
        await loginViaKeycloak(page, profile.unleashUrl, operator);
      }
      await waitUnleashConnected(page);
      await selectAndVerifyProjectInTopBar(page, markerProject);
      await humanPause(page, 900);
      await session.captureStep(
        "01-pod-restart-sqlite-recovered",
        `Redémarrage pod ${profile.campaign} (${oldPod} -> ${newPod}) : SQLite restauré sans perte`,
        { isHeroThumbnail: true },
      );
      chaosProof = {
        mode: `${profile.campaign}-pod-restart-sqlite-recovery`,
        oldPod,
        newPod,
        podChanged: oldPod !== newPod,
      };
    }

    const listed = execUnleashOpQuery(profile, "ListProjects");
    expect(JSON.stringify(listed)).toContain(markerProject);
    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "chaos_k8s_recovery_or_mutex_local_llm",
      layer1_front: `Chaos K8s réel (${String(chaosProof.mode)}) sur ${profile.campaign}`,
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        chaosProof,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { cleanRecoveryUiVerified: true },
      layer5_persistence_f5_and_2nd_session: { markerProjectPersistedAfterChaos: true },
    });

    await session.finalize([
      `Chaos K8s réel (${String(chaosProof.mode)}) validé et rétabli sans perte SQLite sur ${profile.campaign}.`,
    ]);
  });
});
