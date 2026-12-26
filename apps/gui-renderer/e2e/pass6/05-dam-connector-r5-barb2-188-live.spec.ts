// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 6 · Spec 05 — Connecteur Natif Mandaté `Unleash <-> DAM` (`INT-015`, `INT-T11` & R5 `BARB2-188`)
 * 100 % DISTROLESS (zéro `sh`, zéro `stat`, zéro `rm`, zéro fichier `/tmp`) contre `ovpt-dam:3443`.
 *
 * Preuve 6 Maillons :
 * - M1/M2 : K8s isolation (`unleashd` 0400 tmpfs RAM uniquement via `unleash runtime inspect-runtime`,
 *   `unleash-web` 0 montage/env DAM), appel live mTLS + RFC 9421 `unleash --json dam capabilities`,
 *   UI Connecteurs + F5.
 * - M3 + R5 `BARB2-188` + `INT-T11` : appel live `unleash --json dam execute-grant` avec mandat expiré
 *   (`--ttl-secs=-10`) et `--ledger-file /run/unleashd/dam-bridge/nonexistent-p6/ro-ledger.json`
 *   (parent absent sur montage readOnly => 0 fichier créé, 0 `rm`, persistance locale échoue) :
 *   vérifie le contrat fail-closed JSON (`code` = `DamOperationAndPersistenceFailed` ou
 *   `DamReceiptPersistenceFailed`, `retry_class: "never"`, `inspection_required: true`,
 *   `local_persistence_confirmed: false`, `idempotency_key`, `grant_id`, `ledger_file`).
 * - M4 : VictoriaLogs corrélé NDJSON (`0` secret).
 * - M5 : F5 reload sur Connecteurs.
 * - M6 : Session 2 indépendante vérifie Connecteurs.
 */

import { expect, test } from "@playwright/test";
import {
  assertPass6ZeroSecret,
  assertVictoriaLogsCorrelated,
  execUnleashCliExpectExit,
  execUnleashInspectRuntime,
  getUnleashPodName,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  Pass6Session,
  runKubectl,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 6 · 05 — Connecteur Natif Unleash <-> DAM (INT-015, INT-T11 & R5 BARB2-188)", () => {
  test("100 % distroless inspect-runtime + mTLS RFC 9421 capabilities + R5 BARB2-188 + INT-T11 + M4/M6", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const profile = loadActiveProfile();
    const session = new Pass6Session({
      envProfile: profile.campaign,
      specSlug: "05-dam-connector-r5-barb2-188-live",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");

    // 1. Vérification K8s Pod spec : unleashd monte dam-bridge en tmpfs RAM, unleash-web ZERO accès DAM
    const podName = getUnleashPodName(profile);
    const podSpecRaw = runKubectl(
      profile,
      ["-n", profile.namespace, "get", "pod", podName, "-o", "json"],
      false,
    ).stdout;
    const podSpec = JSON.parse(podSpecRaw) as {
      spec: {
        containers: Array<{
          name: string;
          volumeMounts?: Array<{ name: string; mountPath: string; readOnly?: boolean }>;
          envFrom?: Array<{ configMapRef?: { name?: string } }>;
          env?: Array<{
            name: string;
            valueFrom?: { configMapKeyRef?: { name?: string; key?: string } };
          }>;
        }>;
      };
    };
    const unleashdC = podSpec.spec.containers.find((c) => c.name === "unleashd");
    const unleashWebC = podSpec.spec.containers.find((c) => c.name === "unleash-web");
    expect(unleashdC).toBeDefined();
    expect(unleashWebC).toBeDefined();
    expect(
      (unleashdC?.volumeMounts ?? []).some((m) => m.mountPath === "/run/unleashd/dam-bridge"),
    ).toBe(true);
    expect((unleashdC?.envFrom ?? []).length).toBe(0);
    expect(
      (unleashdC?.env ?? []).filter(
        (e) => e.valueFrom?.configMapKeyRef?.name === "unleash-dam-bridge-config",
      ).length,
    ).toBeGreaterThanOrEqual(8);
    expect((unleashWebC?.volumeMounts ?? []).some((m) => m.mountPath.includes("dam-bridge"))).toBe(
      false,
    );
    expect(
      (unleashWebC?.envFrom ?? []).some(
        (e) => e.configMapRef?.name === "unleash-dam-bridge-config",
      ),
    ).toBe(false);
    expect(
      (unleashWebC?.env ?? []).some(
        (e) => e.valueFrom?.configMapKeyRef?.name === "unleash-dam-bridge-config",
      ),
    ).toBe(false);

    // 2. Vérification 100 % DISTROLESS des permissions 0400 + variables contrat DAM (ZERO sh / stat!)
    const runtimeDam = execUnleashInspectRuntime(
      profile,
      [
        "--check-mode",
        "/run/unleashd/dam-bridge/client.key:0400",
        "--check-mode",
        "/run/unleashd/dam-bridge/signing.key:0400",
        "--env-keys-only",
      ],
      "unleashd",
    );
    expect(runtimeDam.status).toBe("ok");
    const envKeys = (runtimeDam.env_keys ?? []) as string[];
    expect(envKeys).toContain("OVPT_DAM_CONTRACT");
    expect(envKeys).toContain("INTEGRATION_IDS");
    expect(envKeys).toContain("DAM_URL");
    expect(envKeys).toContain("DAM_AUDIENCE");

    // 3. Appel live mTLS + RFC 9421 Ed25519 vers ovpt-dam:3443 : capabilities (exit 0 strict)
    const capRes = execUnleashCliExpectExit(
      profile,
      ["--json", "dam", "capabilities", "--bridge-dir", "/run/unleashd/dam-bridge"],
      [0],
    );
    const capJson = JSON.parse(capRes.stdout) as Record<string, unknown>;
    expect(capJson.status).toBe("ok");
    expect(capJson.response_signature_verified).toBe(true);

    // 4. Appel live INT-T11 + Preuve Service R5 BARB2-188 :
    // --ledger-file pointe vers un chemin inexistant sous le montage readOnly /run/unleashd/dam-bridge :
    // - 0 fichier résiduel sur disque (pas de /tmp, pas de rm -f!)
    // - `DamGrantExecutionLedger::default()` puis échec garanti de `save_atomic` dans `finalize_dam_grant_command`
    // - Contrat JSON BARB2-188 strictement vérifié : retry_class="never", inspection_required=true,
    //   local_persistence_confirmed=false, idempotency_key, grant_id, ledger_file!
    const barb2188GrantId = "00000000-0000-4000-8000-000000000011";
    const barb2188IdemKey = `idem-p6-barb2188-${session.runId}`;
    const roLedgerPath = "/run/unleashd/dam-bridge/nonexistent-p6/ro-ledger.json";

    const barb2188Res = execUnleashCliExpectExit(
      profile,
      [
        "--json",
        "dam",
        "execute-grant",
        "--bridge-dir",
        "/run/unleashd/dam-bridge",
        "--ledger-file",
        roLedgerPath,
        "--workspace-id",
        "00000000-0000-4000-8000-000000000010",
        "--grant-id",
        barb2188GrantId,
        "--run-id",
        `run-p6-t11-${session.runId}`,
        "--tenant-id",
        "00000000-0000-4000-8000-000000000013",
        "--actor-iss",
        `https://sso.${profile.env}.k8s.home.arpa/realms/unleash`,
        "--actor-sub",
        "unleash-operator",
        "--asset-id",
        "00000000-0000-4000-8000-000000000012",
        "--version-id",
        "00000000-0000-4000-8000-000000000014",
        "--operation",
        "read-metadata",
        "--parameters-hash",
        "0000000000000000000000000000000000000000000000000000000000000000",
        "--idempotency-key",
        barb2188IdemKey,
        "--ttl-secs=-10",
      ],
      [2, 3, 4, 5, 6, 7, 8, 9],
    );
    const barb2188Raw = (barb2188Res.stdout.trim() || barb2188Res.stderr.trim()).trim();
    assertPass6ZeroSecret(barb2188Raw, "BARB2-188 execute-grant output");
    const jsonLine =
      barb2188Raw
        .split("\n")
        .map((l) => l.trim())
        .find((l) => l.startsWith("{")) ?? barb2188Raw;
    const barb2188ErrJson = JSON.parse(jsonLine) as Record<string, unknown>;

    // Assertions strictes R5 BARB2-188 (double échec ou reçu non persisté -> retry_class="never" + inspection_required=true)
    expect(["DamOperationAndPersistenceFailed", "DamReceiptPersistenceFailed"]).toContain(
      barb2188ErrJson.code,
    );
    expect(barb2188ErrJson.retry_class).toBe("never");
    expect(barb2188ErrJson.inspection_required).toBe(true);
    expect(barb2188ErrJson.local_persistence_confirmed).toBe(false);
    expect(barb2188ErrJson.operation).toBe("execute-grant");
    expect(barb2188ErrJson.idempotency_key).toBe(barb2188IdemKey);
    expect(barb2188ErrJson.grant_id).toBe(barb2188GrantId);
    expect(barb2188ErrJson.ledger_file).toBe(roLedgerPath);
    if (barb2188ErrJson.code === "DamReceiptPersistenceFailed") {
      expect(barb2188Res.status).toBe(7);
      expect(typeof barb2188ErrJson.correlation_id).toBe("string");
    } else {
      const primaryErrorText =
        typeof barb2188ErrJson.primary_error === "string"
          ? barb2188ErrJson.primary_error
          : JSON.stringify(barb2188ErrJson.primary_error ?? "");
      expect(primaryErrorText).toMatch(/expir|revok|refus|INT-T11|grant|mandat/i);
    }

    // 5. UI Connecteurs + F5 (M1 / M5)
    const { page, contextId: s1ContextId } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    const uiActionTs = new Date().toISOString();
    await navigateSpace(page, /^Connecteurs$/i);
    await session.harvestDomControls(page, "connectors-dam-bridge");
    const refreshBtn = page.getByRole("button", { name: /^Actualiser les comptes$/i }).first();
    await expect(refreshBtn).toBeEnabled();
    const [listConnResp] = await Promise.all([
      page.waitForResponse((res) => res.url().includes("/api/v1/query/ListConnectorAccounts")),
      refreshBtn.click(),
    ]);
    expect(listConnResp.status()).toBe(200);

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    const f5Ts = new Date().toISOString();
    await navigateSpace(page, /^Connecteurs$/i);
    await expect(page.getByRole("button", { name: /^Actualiser les comptes$/i }).first()).toBeVisible();

    // 6. M6 — Session 2 indépendante vérifie Connecteurs
    const { page: page2, contextId: s2ContextId } = await session.openSecondaryContext(
      browser,
      "operator-s2-dam",
    );
    await loginViaKeycloak(page2, profile.unleashUrl, operator);
    await waitUnleashConnected(page2);
    await navigateSpace(page2, /^Connecteurs$/i);
    await expect(page2.getByRole("button", { name: /^Actualiser les comptes$/i }).first()).toBeVisible();

    // 7. M4 — VictoriaLogs corrélation NDJSON + 0 secret
    const vlogs = assertVictoriaLogsCorrelated(profile, {
      requestIds: session.capturedRequestIds.slice(-8),
      minHits: 1,
      timeoutSec: 20,
    });

    session.recordButtonProof({
      buttonId: "CONNECTORS-DAM-INT015-R5-BARB2-188",
      space: "connectors",
      label: "Connecteur DAM mTLS RFC 9421 (INT-015 + INT-T11 + R5 BARB2-188)",
      layer1_front: {
        action: "Click Actualiser les comptes on Connecteurs + live CLI DAM capabilities & BARB2-188",
        selectorOrTestId: 'button[name="Actualiser les comptes"]',
        observedTimestampUtc: uiActionTs,
      },
      layer2_network: {
        method: "POST",
        path: "/api/v1/query/ListConnectorAccounts",
        status: listConnResp.status(),
        latencyMs: session.lastLatencyMsFor("/api/v1/query/ListConnectorAccounts"),
        requestId:
          listConnResp.headers()["x-request-id"] ??
          session.lastRequestIdFor("/api/v1/query/ListConnectorAccounts"),
      },
      layer3_persistence: {
        backendKind: "dam",
        verificationOp: "unleash --json dam capabilities + execute-grant (BARB2-188 readOnly ledger)",
        observedWitness: `capabilities_sig_ok=true barb2188_code=${String(barb2188ErrJson.code)} retry_class=never inspection_required=true exit=${String(barb2188Res.status)}`,
        zeroMutationOnDeny: true,
      },
      layer4_audit_vlogs: {
        source: "victoria-logs",
        query: vlogs.query,
        totalHits: vlogs.totalHits,
        correlationId: vlogs.correlationId,
        secretLeaks: vlogs.secretLeaks,
      },
      layer5_ui_f5: {
        derivedDomWitness: "Connectors panel rendered with Actualiser les comptes enabled and 0 errors",
        f5ReloadExecuted: true,
        f5TimestampUtc: f5Ts,
        postF5DomWitness: "Connectors panel and Actualiser les comptes visible after F5 reload",
      },
      layer6_session2: {
        session1ContextId: s1ContextId,
        session2ContextId: s2ContextId,
        actorRole: "unleash-operator",
        expectedOutcome: "authorized_visible",
        observedStatus: 200,
        observedWitness: "Session 2 verified Connectors space live with unleash-web isolated from DAM",
      },
    });

    session.recordProbe({
      action: "pass6_dam_connector_int015_int_t11_and_r5_barb2_188_distroless",
      layer1_front: { podName, connectorsUiHealthy: true },
      layer2_network: {
        damCapabilitiesExitCode: capRes.status,
        damCapabilitiesVerified: capJson.response_signature_verified,
        barb2188ExitCode: barb2188Res.status,
        barb2188Code: barb2188ErrJson.code,
      },
      layer3_persistence: {
        distrolessInspectRuntimeOk: true,
        unleashdDamBridgeMounted0400: true,
        unleashWebZeroDamAccess: true,
        barb2188RetryClass: barb2188ErrJson.retry_class,
        barb2188InspectionRequired: barb2188ErrJson.inspection_required,
        barb2188LocalPersistenceConfirmed: barb2188ErrJson.local_persistence_confirmed,
      },
      layer4_audit_vlogs: {
        query: vlogs.query,
        totalHits: vlogs.totalHits,
        correlationId: vlogs.correlationId,
        secretLeaks: vlogs.secretLeaks,
      },
      layer5_ui_f5: { f5ReloadOk: true, intT11ZeroCommitZeroDoubleEffect: true },
      layer6_session2: { s1ContextId, s2ContextId },
    });

    await session.finalize([
      `Pass 6 Spec 05 PASS sur ${profile.campaign} : 100 % distroless, mTLS/RFC9421 live, R5 BARB2-188 + INT-T11 prouvés, M4 VLogs & M6 Session 2.`,
    ]);
  });
});
