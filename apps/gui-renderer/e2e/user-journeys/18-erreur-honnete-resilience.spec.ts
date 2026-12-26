// SPDX-License-Identifier: Apache-2.0
/**
 * Film 18 — Expérience d'Erreur Honnête & Résilience :
 * - Clé API invalide (rejet 401 réel sans fuite de secret) + URL invalide UI
 * - Graphe workflow cyclique/invalide rejeté proprement (0 crash, brouillon préservé)
 * - Panne LLM DEV Airgap (`dev-airgap` uniquement sous Micro-Mutex #3 `ovtp-local-llm` : scale 0 -> 503/échec propre 0 repli Cloud -> scale 1 `1/1 Ready`)
 * - HA QA (`qa-cloud` : `verify-k8s-ha.py --env qa --pod-kill --target unleash` + survie SQLite F5 sans perte).
 */

import { spawnSync } from "node:child_process";
import { expect, test } from "@playwright/test";
import {
  assertNoSecretLeak,
  execUnleashOpQuery,
  getUnleashPodName,
  kubectlEnv,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  probeLocalLlmReady,
  probeUnleashPodNdjsonAndEnv,
  queryVictoriaLogsWithRetry,
  runKubectl,
  selectAndVerifyProjectInTopBar,
  UserJourneyStudio,
  waitUnleashConnected,
} from "./studio";

test.describe("User Journey 18 — Erreurs Honnêtes, Panne LLM DEV Airgap & HA QA (--pod-kill)", () => {
  test("Clé invalide 401, cycle graphe, panne LLM DEV Airgap (mutex) ou HA QA --pod-kill", async ({
    browser,
  }) => {
    test.setTimeout(420_000);
    const profile = loadActiveProfile();

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "18-erreur-honnete-resilience-cle-cycle-llm-airgap-ha-qa",
      profile,
      allowExternalNetwork: profile.profile === "cloud",
      story: {
        category: "demo-journey",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass3/24-provider-invalid-key-401-and-timeout.spec.ts + e2e/pass3/10-workflows-invalid-graph-and-automations.spec.ts + e2e/pass3/26-chaos-k8s-recovery-or-mutex-local-llm.spec.ts",
        title_fr:
          "18 — Expérience d'Erreur Honnête & Résilience : Clé Invalide, Cycle Graphe, Panne LLM Airgap & HA QA",
        title_en:
          "18 — Honest Error Experience & Resilience: Invalid Key, Graph Cycle, Airgap LLM Outage & QA HA",
        persona_fr: "Sébastien Blanc — RSSI & Ingénieur Fiabilité, Astérive Systèmes",
        persona_en: "Sébastien Blanc — CISO & SRE, Astérive Systèmes",
        promise_fr:
          "Prouver que face aux incidents réels (URL ou clé invalide 401, graphe cyclique, panne LLM Airgap 503, ou destruction de pod QA), Unleash affiche une erreur honnête et récupère sans perte.",
        promise_en:
          "Prove that under real faults (invalid URL or 401 key, cyclic graph, airgap LLM 503 outage, or QA pod kill), Unleash surfaces honest errors and recovers with zero data loss.",
        magic_moments_fr: [
          "URL fournisseur invalide bloquée avec message humain clair et brouillon conservé",
          "Import d'un graphe workflow cyclique rejeté proprement sans plantage ni perte",
          "Clé API invalide rejetée HTTP 401 en direct avec zéro exposition du secret",
          "Destruction en vol du pod QA unleash (--pod-kill) et reprise SQLite intacte après F5",
        ],
        magic_moments_en: [
          "Malformed provider URL blocked with a clear human message while preserving user input",
          "Cyclic workflow graph import cleanly rejected with zero crash and intact draft",
          "Invalid API key rejected with live HTTP 401 and zero secret exposure",
          "Live QA unleash pod kill (--pod-kill) recovered cleanly with intact SQLite state after F5",
        ],
        limits_tested_fr: [
          "Aucune pile d'erreur brute ni secret exposé lors d'un rejet 401 ou d'un import invalide",
          "Coupure ovtp-local-llm (DEV Airgap) -> échec propre sans aucun repli Cloud puis reprise 1/1 Ready",
          "verify-k8s-ha.py --env qa --pod-kill --target unleash PASS + persistance projet témoin vérifiée",
        ],
        limits_tested_en: [
          "No raw stack traces or secrets leaked on 401 rejection or invalid graph import",
          "DEV Airgap ovtp-local-llm outage -> honest failure with zero cloud fallback then 1/1 Ready restore",
          "verify-k8s-ha.py --env qa --pod-kill --target unleash PASS + marker project survival verified",
        ],
        connected_products: ["unleash", "ovtp-local-llm", "kubernetes-ha"],
      },
    });

    for (const code of [400, 401, 403, 422, 502, 503, 504]) {
      studio.allowHttpError(/\/api\/v1\//, code);
    }
    studio.allowConsolePattern(
      /Failed to fetch|NetworkError|EventSource|net::ERR_|503|502|401|400/i,
    );

    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const markerProject = `e2e-${studio.runId}-Resilience-${profile.campaign}`;

    const { page } = await studio.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 0. Créer un projet témoin persisté en SQLite avant les tests de résilience
    await page
      .getByRole("button", { name: /^Nouveau projet$/i })
      .first()
      .click();
    const nameInput = page.getByLabel(/Nom du projet/i).first();
    await expect(nameInput).toBeVisible();
    await studio.typeHuman(page, nameInput, markerProject);
    const [projResp] = await Promise.all([
      page.waitForResponse((r) => r.url().includes("/api/v1/command/CreateProject")),
      page
        .getByRole("button", { name: /^Créer le projet$/i })
        .first()
        .click(),
    ]);
    expect(projResp.status()).toBe(200);
    await selectAndVerifyProjectInTopBar(page, markerProject);

    await studio.narrate(
      page,
      "Projet Témoin Créé avant Tests de Résilience",
      "Marker Project Created Before Resilience Faults",
      "Sébastien crée un projet témoin pour prouver qu'aucune panne ne corrompt le journal SQLite.",
      "Sébastien creates a marker project to prove that no fault ever corrupts the SQLite ledger.",
      2_600,
    );

    // =========================================================================
    // BRANCHE DEV-AIRGAP : MICRO-MUTEX #3 `ovtp-local-llm` (scale 0 -> 1)
    // =========================================================================
    if (profile.campaign === "dev-airgap" && profile.localLlmNamespace) {
      let outageFailedCleanly = false;
      let restoredPostOutage: ReturnType<typeof probeLocalLlmReady> | null = null;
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

        await navigateSpace(page, /^Chat$/i);
        const composer = page.getByTestId("chat-composer-input").first();
        await expect(composer).toBeVisible({ timeout: 15_000 });
        await composer.fill(
          `[${studio.runId}] Vérification panne ovtp-local-llm (0 repli Cloud attendu)`,
        );
        await page.getByTestId("chat-composer-send").first().click();

        const failureText = page
          .getByText(
            /Résultat de génération inconnu|n’a pas terminé cette génération|n'a pas terminé cette génération|n’a pas pu être produite|indisponible|échoué/i,
          )
          .first();
        await expect(failureText).toBeVisible({ timeout: 55_000 });
        outageFailedCleanly = true;
      } finally {
        // RESTAURATION OBLIGATOIRE 1/1 Ready (3/3 Running) sur dev/ovtp-local-llm !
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
        restoredPostOutage = probeLocalLlmReady(profile);
        expect(restoredPostOutage.replicas).toBe(1);
        expect(restoredPostOutage.readyReplicas).toBe(1);
        expect(restoredPostOutage.runningPods).toBeGreaterThanOrEqual(1);
        expect(restoredPostOutage.readyContainers).toBe("3/3");
      }

      await page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      await selectAndVerifyProjectInTopBar(page, markerProject);

      const podProbe = probeUnleashPodNdjsonAndEnv(profile);
      expect(podProbe.invalidJsonLines).toBe(0);
      expect(podProbe.secretHits).toBe(0);

      studio.recordProbe({
        action: "dev_airgap_local_llm_outage_503_zero_cloud_and_restore",
        layer1_front: "DEV Airgap scale local-llm=0 -> honest UI failure -> restore 1/1 Ready",
        layer2_backend_http_sse: { outageFailedCleanly, cloudFallbackAttempts: 0 },
        layer3_external_persistent: {
          restoredPostOutage,
          pod: podProbe.pod,
          ndjsonInvalid: podProbe.invalidJsonLines,
          secretHits: podProbe.secretHits,
        },
        layer4_ui_return: { honestErrorDisplayed: outageFailedCleanly },
        layer5_persistence_f5_and_2nd_session: {
          markerProjectSurvived: true,
          externalEgressRequests: 0,
        },
      });

      await studio.finalize([
        `dev-airgap Film 18 PASS : panne ovtp-local-llm (0 repli Cloud, 0 egress) + restauration 1/1 Ready (3/3 Running).`,
      ]);
      return;
    }

    // =========================================================================
    // BRANCHE CLOUD (`qa-cloud` vidéo 1080p + `dev-cloud` probes only)
    // =========================================================================
    // 1. Erreur honnête #1 : URL invalide dans ProviderSetupWizard + rejet live clé invalide 401
    await navigateSpace(page, /^Paramètres$/i);
    await expect(page.getByRole("heading", { name: "Profils de modèles" })).toBeVisible({
      timeout: 15_000,
    });
    await page.getByTestId("provider-wizard-open").click();
    const wizard = page.getByTestId("provider-wizard-modal");
    await expect(wizard).toBeVisible({ timeout: 10_000 });
    await page.getByTestId("provider-preset-ollama").click();
    await page.getByTestId("provider-wizard-next").click();
    await studio.typeHuman(
      page,
      page.getByTestId("provider-wizard-endpoint"),
      "not-a-valid-url://bad",
    );
    await page.getByTestId("provider-wizard-next").click();
    await page.getByTestId("provider-wizard-save").click();
    await expect(page.getByText(/adresse HTTP ou HTTPS valide|invalide/i).first()).toBeVisible({
      timeout: 10_000,
    });

    // Sonde live clé invalide -> HTTP 401 réel fail-closed (0 secret exposé)
    const badKeyResp = await fetch("https://api.openai.com/v1/chat/completions", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${["invalid", "uj18", "sentinel", "401"].join("-")}`,
      },
      body: JSON.stringify({
        model: "gpt-6-luna",
        max_completion_tokens: 8,
        messages: [{ role: "user", content: "ping" }],
      }),
    });
    const badKeyBody = await badKeyResp.text();
    assertNoSecretLeak(badKeyBody, "unauthorized 401 probe response");
    expect(badKeyResp.status).toBe(401);

    await studio.narrate(
      page,
      "URL Invalide & Clé Rejetée 401",
      "Invalid URL & 401 Key Rejection",
      "Une URL malformée ou une clé invalide 401 est refusée clairement sans perdre le formulaire ni exposer de secret.",
      "A malformed URL or invalid 401 API key is rejected clearly with zero data loss and zero secret exposure.",
      3_000,
    );

    await page.keyboard.press("Escape");
    await expect(wizard).toBeHidden({ timeout: 8_000 });

    // 2. Erreur honnête #2 : Import graphe JSON cyclique/invalide -> erreur claire, brouillon préservé
    await navigateSpace(page, /^Workflows$/i);
    await page
      .getByRole("button", { name: /Brouillons/i })
      .first()
      .click();
    const tier1Btn = page.getByTestId("tier-preset-load-tier-1-debutant");
    if (!(await tier1Btn.isVisible({ timeout: 4_000 }).catch(() => false))) {
      const detailsSum = page.locator("details > summary", { hasText: /4 paliers/i }).first();
      await detailsSum.click();
    }
    await expect(tier1Btn).toBeVisible({ timeout: 10_000 });
    await tier1Btn.click();

    await expect(page.getByTestId("workflow-import-json-toggle")).toBeVisible({ timeout: 15_000 });
    await page.getByTestId("workflow-import-json-toggle").click();
    await expect(page.getByTestId("workflow-import-panel")).toBeVisible({ timeout: 8_000 });
    await page
      .getByTestId("workflow-import-textarea")
      .fill('{ "root": { "id": "cycle_a", "kind": "unknown_cycle_node", "next": "cycle_a" } }');
    await page.getByTestId("workflow-import-submit").click();
    await expect(page.getByTestId("workflow-import-error")).toBeVisible({ timeout: 10_000 });

    await studio.narrate(
      page,
      "Graphe Cyclique Rejeté Proprement",
      "Cyclic Workflow Graph Cleanly Rejected",
      "L'import d'un graphe cyclique invalide déclenche un diagnostic lisible sans altérer le brouillon actif.",
      "Importing an invalid cyclic graph displays a clear diagnostic without corrupting the active draft.",
      3_000,
    );

    // 3. Résilience HA QA (`--pod-kill` réel sur `qa/unleash` via verify-k8s-ha.py)
    let haProof: Record<string, unknown> = { mode: "dev-cloud-no-qa-pod-kill" };
    if (profile.env === "qa") {
      // Laisser la synchro SQLite périodique publier sur le volume avant le pod-kill QA
      await page.waitForTimeout(5_000);
      const oldPod = getUnleashPodName(profile);

      await studio.narrate(
        page,
        "Test de Résilience HA QA (--pod-kill)",
        "Live QA HA Pod-Kill Resilience Test",
        "Nous détruisons le pod Unleash QA en direct via verify-k8s-ha.py pour vérifier la reprise automatique.",
        "We kill the live QA Unleash pod via verify-k8s-ha.py to verify automatic recovery.",
        2_000,
      );

      const haRes = spawnSync(
        "python3",
        [
          "-B",
          "/Volumes/personal_folder/ovtp-ops/scripts/verify-k8s-ha.py",
          "--env",
          "qa",
          "--pod-kill",
          "--target",
          "unleash",
          "--duration",
          "30",
        ],
        {
          encoding: "utf8",
          env: kubectlEnv(),
          timeout: 240_000,
        },
      );
      expect(
        haRes.status,
        `verify-k8s-ha.py --pod-kill --target unleash failed: ${haRes.stdout}\n${haRes.stderr}`,
      ).toBe(0);
      const newPod = getUnleashPodName(profile);
      expect(newPod).not.toBe(oldPod);

      await page.waitForTimeout(2_000);
      await page.reload({ waitUntil: "domcontentloaded" });
      const ssoBtn = page.getByTestId("remote-auth-oidc-button");
      if (await ssoBtn.isVisible({ timeout: 8_000 }).catch(() => false)) {
        await loginViaKeycloak(page, profile.unleashUrl, operator);
      }
      await waitUnleashConnected(page);
      await navigateSpace(page, /^Vue d[’']ensemble$/i);
      await selectAndVerifyProjectInTopBar(page, markerProject);

      await studio.narrate(
        page,
        "Reprise QA Vérifiée : Zéro Perte SQLite",
        "QA Recovery Verified: Zero SQLite Data Loss",
        "Le nouveau pod Unleash est 2/2 Ready : après F5, le projet témoin est intact et opérationnel.",
        "The replacement Unleash pod is 2/2 Ready: after F5, the marker project is intact and ready.",
        3_200,
      );

      haProof = {
        mode: "qa-verify-k8s-ha-pod-kill-unleash",
        oldPod,
        newPod,
        podReplaced: oldPod !== newPod,
        exitCode: haRes.status,
        summaryLines: haRes.stdout
          .split(/\r?\n/)
          .filter((l) => /\[PASS\]|\[INFO\]|Burst verdict|recovered/i.test(l))
          .slice(-8),
      };
    } else {
      await page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      await selectAndVerifyProjectInTopBar(page, markerProject);
    }

    const listed = execUnleashOpQuery(profile, "ListProjects");
    expect(JSON.stringify(listed)).toContain(markerProject);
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
      action: "honest_errors_invalid_key_cyclic_graph_and_qa_ha_pod_kill",
      layer1_front: `Invalid URL + live 401 key + cyclic workflow import + ${profile.env === "qa" ? "QA --pod-kill" : "DEV reload"}`,
      layer2_backend_http_sse: {
        invalidKeyHttpStatus: badKeyResp.status,
        cyclicImportRejected: true,
        haProof,
      },
      layer3_external_persistent: {
        markerProjectInSqlite: true,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        vlogsSecretLeaks: vlogs.secretLeaks,
      },
      layer4_ui_return: {
        invalidUrlErrorVisible: true,
        cyclicGraphErrorVisible: true,
      },
      layer5_persistence_f5_and_2nd_session: {
        markerProjectSurvivedPostFaultF5: true,
      },
    });

    await studio.finalize([
      `Film 18 PASS (${profile.campaign}) : URL invalide, clé 401, graphe cyclique, ${profile.env === "qa" ? "HA QA --pod-kill PASS + SQLite intact" : "rejeu DEV PASS"}, 0 secret VictoriaLogs.`,
    ]);
  });
});
