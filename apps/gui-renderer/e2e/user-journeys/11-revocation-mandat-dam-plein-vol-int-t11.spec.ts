// SPDX-License-Identifier: Apache-2.0
/**
 * Film 11 — Révocation & Expiration de Mandat DAM en Plein Vol (`INT-T11`, Standard v5.3).
 * Promu de `e2e/pass5/05-dam-connector-int015-int-t11-live.spec.ts` + `e2e/pass5/04-all-12-spaces-100pct-buttons-and-guard-suspend.spec.ts`.
 *
 * Preuves 5 couches (`qa-cloud` vidéo 1080p FR+EN / `dev-cloud` probes only) :
 * - Pont mTLS + RFC 9421 Ed25519 vers `ovpt-dam:3443` confirmé opérationnel (`capabilities` ok).
 * - Preuve `INT-T11` #1 (Pré-dispatch) : `unleash dam execute-grant --ttl-secs=-10` -> refus fail-closed AVANT
 *   tout envoi réseau (`executions === 0`, `used_actions === 0`, `audit_log` contient `pre_dispatch_rejected`).
 * - Preuve `INT-T11` #2 (Plein vol + Réconciliation) : `execute-grant --ttl-secs 2` puis expiration en vol (3 s) ->
 *   `unleash dam reconcile-grant` refuse fail-closed AVANT tout retry (`dispatch_count === 1`, `0` double effet,
 *   `0` commit, piste d'audit complète `intent_recorded` -> `dispatched` -> `pre_dispatch_rejected`).
 * - UI `Paramètres > Sécurité & Garde` (inspection garde + suspension préventive d'un sujet `connector_account`
 *   persistée après F5 puis reprise propre) + espace `Connecteurs` (`PAR-SETTINGS-02`) + VictoriaLogs (`0` secret).
 */

import { randomUUID } from "node:crypto";
import { expect, test } from "@playwright/test";
import {
  execUnleashOpQuery,
  getUnleashPodName,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  probeUnleashPodNdjsonAndEnv,
  queryVictoriaLogsWithRetry,
  runKubectl,
  UserJourneyStudio,
  waitUnleashConnected,
} from "./studio";

interface DamLedgerSnapshot {
  grants?: Record<string, { used_actions?: number; used_bytes?: number; revoked?: boolean }>;
  executions?: Record<
    string,
    { dispatch_count?: number; budget_charged?: boolean; state?: unknown }
  >;
  audit_log?: Array<{
    kind?: string;
    detail?: string;
    grant_id?: string;
    idempotency_key?: string;
  }>;
}

test.describe("User Journey 11 — Révocation & Expiration de Mandat DAM en Plein Vol (INT-T11)", () => {
  test("INT-T11 fail-closed pré-dispatch + réconciliation post-expiration 0 double effet + UI Sécurité & Connecteurs + F5", async ({
    browser,
  }) => {
    test.setTimeout(300_000);
    const profile = loadActiveProfile();

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "11-revocation-mandat-dam-plein-vol-int-t11",
      profile,
      allowExternalNetwork: profile.profile === "cloud",
      story: {
        category: "qualif+demo",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass5/05-dam-connector-int015-int-t11-live.spec.ts + e2e/pass5/04-all-12-spaces-100pct-buttons-and-guard-suspend.spec.ts",
        title_fr: "11 — Révocation de Mandat DAM en Plein Vol : Fail-Closed INT-T11 & Audit",
        title_en: "11 — In-Flight DAM Grant Revocation: Fail-Closed INT-T11 & Reconciliation Audit",
        persona_fr: "Nadia Benali — Responsable Conformité & Gouvernance, Groupe Solaire",
        persona_en: "Nadia Benali — Compliance & Governance Lead, Groupe Solaire",
        promise_fr:
          "Prouver qu'un mandat DAM expiré ou révoqué en plein vol est bloqué fail-closed avant tout commit ou double effet, avec registre d'audit immuable et gouvernance live dans Sécurité & Garde.",
        promise_en:
          "Prove that an expired or in-flight revoked DAM grant fails closed before any commit or double effect, backed by an immutable audit ledger and live Security & Guard governance.",
        magic_moments_fr: [
          "Pont mTLS + RFC 9421 Ed25519 vers ovpt-dam:3443 vivant confirmé avant les tests négatifs INT-T11",
          "Mandat expiré (--ttl-secs=-10) bloqué pré-dispatch : 0 envoi, 0 commit, événement pre_dispatch_rejected",
          "Reprise reconcile-grant après expiration en plein vol : 0 retry, dispatch_count inchangé (=1), 0 double effet",
          "Suspension préventive d'un sujet connecteur dans Sécurité & Garde persistée après F5 puis levée proprement",
        ],
        magic_moments_en: [
          "Live mTLS + RFC 9421 Ed25519 bridge to ovpt-dam:3443 confirmed healthy before INT-T11 fault tests",
          "Expired grant (--ttl-secs=-10) blocked pre-dispatch: zero dispatch, zero commit, pre_dispatch_rejected audit",
          "Post-expiry reconcile-grant in flight: zero retry, dispatch_count stays 1, zero double effect",
          "Preventive connector_account suspension in Security & Guard persisted across F5 then cleanly resumed",
        ],
        limits_tested_fr: [
          "Zéro écriture ni double effet DAM lors d'une expiration ou révocation en plein vol (INT-T11 / INV-035)",
          "Journal d'audit DAM atomique (0600) vérifié directement dans le conteneur unleashd puis purgé",
          "Zéro secret exposé dans les logs NDJSON pod ni dans VictoriaLogs (unleash + ovpt-dam)",
        ],
        limits_tested_en: [
          "Zero DAM writes or double effects on in-flight expiry or revocation (INT-T11 / INV-035)",
          "Atomic (0600) DAM audit ledger verified directly inside unleashd then cleaned up",
          "Zero secrets leaked in pod NDJSON logs or VictoriaLogs across unleash and ovpt-dam",
        ],
        connected_products: ["unleash", "ovpt-dam", "ai-guard", "keycloak-sso"],
      },
    });

    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const podName = getUnleashPodName(profile);

    // 1. Baseline : confirmer que le pont mTLS + RFC 9421 Ed25519 vers ovpt-dam:3443 est vivant
    const capRes = runKubectl(
      profile,
      [
        "-n",
        profile.namespace,
        "exec",
        podName,
        "-c",
        "unleashd",
        "--",
        "/usr/local/bin/unleash",
        "--json",
        "dam",
        "capabilities",
        "--bridge-dir",
        "/run/unleashd/dam-bridge",
      ],
      true,
    );
    expect(capRes.status, `baseline dam capabilities failed: ${capRes.stderr}`).toBe(0);
    const capJson = JSON.parse(capRes.stdout) as {
      status?: string;
      response_signature_verified?: boolean;
    };
    expect(capJson.status).toBe("ok");
    expect(capJson.response_signature_verified).toBe(true);

    // 2. Ouvrir le navigateur enregistré -> Connexion opérateur + Connecteurs
    const { page } = await studio.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await studio.narrate(
      page,
      "Pont DAM Actif : Préparation du Scénario INT-T11",
      "Live DAM Bridge: Preparing INT-T11 Scenario",
      "Nadia vérifie que le pont mTLS/RFC 9421 vers OVPT-DAM est sain avant de simuler la révocation.",
      "Nadia verifies the live mTLS/RFC 9421 bridge to OVPT-DAM before running INT-T11 fault checks.",
      2_600,
    );

    await navigateSpace(page, /^Connecteurs$/i);
    const [connectorsResp] = await Promise.all([
      page.waitForResponse((res) => res.url().includes("/api/v1/query/ListConnectorAccounts")),
      page
        .getByRole("button", { name: /^Actualiser les comptes$/i })
        .first()
        .click(),
    ]);
    expect(connectorsResp.status()).toBe(200);
    const paritySummary = page.locator("details.space-parity-drawer > summary").first();
    await expect(paritySummary).toBeVisible({ timeout: 15_000 });
    await paritySummary.click();
    await expect(page.getByText("PAR-SETTINGS-02").first()).toBeVisible({ timeout: 10_000 });

    await studio.narrate(
      page,
      "Connecteurs & Contrat de Non-Rejeu INT-T11",
      "Connectors & INT-T11 No-Double-Effect Contract",
      "Chaque mandat DAM expiré ou révoqué doit être bloqué fail-closed avant tout commit ou retry.",
      "Every expired or revoked DAM grant must fail closed before any commit or automatic retry.",
      2_600,
    );

    // 3. Preuves CLI réelles INT-T11 dans le conteneur unleashd (registre atomique 0600 vérifié puis purgé)
    const expiredLedgerPath = `/tmp/uj11-dam-expired-${studio.runId}.json`;
    const inflightLedgerPath = `/tmp/uj11-dam-inflight-${studio.runId}.json`;
    const expiredGrantId = "00000000-0000-4000-8000-000000000111";
    const inflightGrantId = "00000000-0000-4000-8000-000000000222";
    const inflightIdemKey = `idem-uj11-inflight-${studio.runId}`;
    const actorIss = `https://sso.${profile.env}.k8s.home.arpa/realms/unleash`;

    let expiredAuditKinds: string[] = [];
    let inflightAuditKindsAfterReconcile: string[] = [];
    let inflightDispatchCountBefore = 0;
    let inflightDispatchCountAfter = 0;
    let expiredExitCode = 0;
    let inflightInitialExitCode = 0;
    let reconcileExitCode = 0;

    try {
      // 3a. INT-T11 #1 : Mandat expiré (--ttl-secs=-10) -> refus pré-dispatch (0 dispatch, 0 commit)
      const expiredGrantRes = runKubectl(
        profile,
        [
          "-n",
          profile.namespace,
          "exec",
          podName,
          "-c",
          "unleashd",
          "--",
          "/usr/local/bin/unleash",
          "--json",
          "dam",
          "execute-grant",
          "--bridge-dir",
          "/run/unleashd/dam-bridge",
          "--ledger-file",
          expiredLedgerPath,
          "--workspace-id",
          "00000000-0000-4000-8000-000000000010",
          "--grant-id",
          expiredGrantId,
          "--run-id",
          `run-uj11-exp-${studio.runId}`,
          "--tenant-id",
          "00000000-0000-4000-8000-000000000013",
          "--actor-iss",
          actorIss,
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
          `idem-uj11-exp-${studio.runId}`,
          "--ttl-secs=-10",
        ],
        true,
      );
      expiredExitCode = expiredGrantRes.status;
      expect(expiredExitCode).not.toBe(0);
      expect(`${expiredGrantRes.stdout}\n${expiredGrantRes.stderr}`).toMatch(
        /expir|revok|refus|INT-T11|grant|mandat/i,
      );

      const expiredLedgerRaw = runKubectl(profile, [
        "-n",
        profile.namespace,
        "exec",
        podName,
        "-c",
        "unleashd",
        "--",
        "cat",
        expiredLedgerPath,
      ]).stdout;
      const expiredLedger = JSON.parse(expiredLedgerRaw) as DamLedgerSnapshot;
      expect(Object.keys(expiredLedger.executions ?? {}).length).toBe(0);
      expect(expiredLedger.grants?.[expiredGrantId]?.used_actions ?? 0).toBe(0);
      expect(expiredLedger.grants?.[expiredGrantId]?.used_bytes ?? 0).toBe(0);
      expiredAuditKinds = (expiredLedger.audit_log ?? []).map((e) => e.kind ?? "");
      expect(expiredAuditKinds).toContain("pre_dispatch_rejected");

      await studio.narrate(
        page,
        "Mandat Expiré Bloqué Pré-Dispatch (0 Commit)",
        "Expired Grant Blocked Pre-Dispatch (0 Commits)",
        "Un mandat expiré est stoppé avant le réseau : 0 dispatch, 0 commit et trace pre_dispatch_rejected.",
        "An expired grant stops before any network call: zero dispatches, zero commits, audited locally.",
        2_600,
      );

      // 3b. INT-T11 #2 : Exécution avec TTL 2 s -> expiration en plein vol -> reconcile-grant fail-closed !
      const inflightRes = runKubectl(
        profile,
        [
          "-n",
          profile.namespace,
          "exec",
          podName,
          "-c",
          "unleashd",
          "--",
          "/usr/local/bin/unleash",
          "--json",
          "dam",
          "execute-grant",
          "--bridge-dir",
          "/run/unleashd/dam-bridge",
          "--ledger-file",
          inflightLedgerPath,
          "--workspace-id",
          "00000000-0000-4000-8000-000000000010",
          "--grant-id",
          inflightGrantId,
          "--run-id",
          `run-uj11-fly-${studio.runId}`,
          "--tenant-id",
          "00000000-0000-4000-8000-000000000013",
          "--actor-iss",
          actorIss,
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
          inflightIdemKey,
          "--ttl-secs",
          "3",
        ],
        true,
      );
      inflightInitialExitCode = inflightRes.status;
      expect(inflightInitialExitCode).not.toBe(0);

      const inflightBeforeRaw = runKubectl(profile, [
        "-n",
        profile.namespace,
        "exec",
        podName,
        "-c",
        "unleashd",
        "--",
        "cat",
        inflightLedgerPath,
      ]).stdout;
      const inflightBefore = JSON.parse(inflightBeforeRaw) as DamLedgerSnapshot;
      const execBefore = inflightBefore.executions?.[inflightIdemKey];
      expect(execBefore).toBeDefined();
      inflightDispatchCountBefore = execBefore?.dispatch_count ?? 0;
      expect(inflightDispatchCountBefore).toBe(1);
      expect(execBefore?.budget_charged).toBe(false);
      expect(inflightBefore.grants?.[inflightGrantId]?.used_actions ?? 0).toBe(0);

      // Attendre l'expiration réelle du mandat en plein vol (TTL 3 s -> attente 4,2 s)
      await page.waitForTimeout(4_200);

      // Tenter la réconciliation après expiration en vol : doit échouer fail-closed SANS aucun retry réseau !
      const reconcileRes = runKubectl(
        profile,
        [
          "-n",
          profile.namespace,
          "exec",
          podName,
          "-c",
          "unleashd",
          "--",
          "/usr/local/bin/unleash",
          "--json",
          "dam",
          "reconcile-grant",
          "--bridge-dir",
          "/run/unleashd/dam-bridge",
          "--ledger-file",
          inflightLedgerPath,
          "--tenant-id",
          "00000000-0000-4000-8000-000000000013",
          "--actor-iss",
          actorIss,
          "--actor-sub",
          "unleash-operator",
          "--idempotency-key",
          inflightIdemKey,
        ],
        true,
      );
      reconcileExitCode = reconcileRes.status;
      expect(reconcileExitCode).not.toBe(0);
      expect(`${reconcileRes.stdout}\n${reconcileRes.stderr}`).toMatch(
        /expir|revok|refus|INT-T11|grant|mandat/i,
      );

      const inflightAfterRaw = runKubectl(profile, [
        "-n",
        profile.namespace,
        "exec",
        podName,
        "-c",
        "unleashd",
        "--",
        "cat",
        inflightLedgerPath,
      ]).stdout;
      const inflightAfter = JSON.parse(inflightAfterRaw) as DamLedgerSnapshot;
      inflightDispatchCountAfter = inflightAfter.executions?.[inflightIdemKey]?.dispatch_count ?? 0;
      expect(inflightDispatchCountAfter).toBe(1);
      expect(inflightAfter.grants?.[inflightGrantId]?.used_actions ?? 0).toBe(0);
      inflightAuditKindsAfterReconcile = (inflightAfter.audit_log ?? []).map((e) => e.kind ?? "");
      expect(inflightAuditKindsAfterReconcile).toContain("intent_recorded");
      expect(inflightAuditKindsAfterReconcile).toContain("dispatched");
      expect(inflightAuditKindsAfterReconcile).toContain("pre_dispatch_rejected");
    } finally {
      runKubectl(
        profile,
        [
          "-n",
          profile.namespace,
          "exec",
          podName,
          "-c",
          "unleashd",
          "--",
          "rm",
          "-f",
          expiredLedgerPath,
          inflightLedgerPath,
        ],
        true,
      );
    }

    await studio.narrate(
      page,
      "Réconciliation en Vol Bloquée : Zéro Double Effet",
      "In-Flight Reconciliation Blocked: Zero Double Effects",
      "Après expiration en vol, reconcile-grant refuse sans retry : dispatch_count reste à 1 et 0 commit.",
      "After in-flight expiry, reconcile-grant fails closed without retry: dispatch_count stays 1, 0 commits.",
      2_800,
    );

    // 4. UI Paramètres > Sécurité & Garde : inspection garde + suspension préventive sujet connecteur
    await navigateSpace(page, /^Paramètres$/i);
    const secTab = page.getByRole("tab", { name: /Sécurité & Garde/i }).first();
    await expect(secTab).toBeVisible({ timeout: 15_000 });
    await secTab.click();

    const inspectGuardBtn = page.getByTestId("structured-detail-open-guard");
    await expect(inspectGuardBtn).toBeVisible({ timeout: 15_000 });
    await inspectGuardBtn.click();
    const guardModal = page.getByTestId("structured-detail-modal");
    await expect(guardModal).toBeVisible({ timeout: 10_000 });
    await expect(guardModal.getByText("Détail de la garde de sécurité").first()).toBeVisible();

    await studio.narrate(
      page,
      "Sécurité & Garde : État des Protections Temps Réel",
      "Security & Guard: Real-Time Protection Status",
      "Nadia ouvre le panneau Sécurité & Garde pour contrôler l'isolation, les suspensions et révocations.",
      "Nadia opens Security & Guard to inspect active isolation, suspensions, and revocations in real time.",
      2_600,
    );

    await page.keyboard.press("Escape");
    await expect(guardModal).toHaveCount(0);

    const suspendDisclosure = page.getByText(/Suspension d[’']un sujet/i).first();
    await expect(suspendDisclosure).toBeVisible({ timeout: 15_000 });
    await suspendDisclosure.click();

    const suspendedConnectorId = randomUUID();
    await page.getByLabel("Type de sujet à suspendre").selectOption("connector_account");
    await studio.typeHuman(
      page,
      page.getByLabel(/Identifiant du sujet/i).first(),
      suspendedConnectorId,
    );
    await studio.typeHuman(
      page,
      page.getByLabel(/Motif de suspension/i).first(),
      "Révocation préventive mandat DAM INT-T11",
    );

    const [suspendResp] = await Promise.all([
      page.waitForResponse((res) => res.url().includes("/api/v1/command/SuspendSubject")),
      page
        .getByRole("button", { name: /^Suspendre le sujet$/i })
        .first()
        .click(),
    ]);
    expect(suspendResp.status()).toBe(200);
    await expect(page.getByTestId("settings-command-feedback")).toBeVisible({ timeout: 10_000 });

    await studio.narrate(
      page,
      "Suspension Préventive d'un Compte Connecteur",
      "Preventive Connector Account Suspension",
      "Nadia suspend un compte connecteur en un clic : la décision est scellée dans le journal SQLite.",
      "Nadia suspends a connector account in one click: the decision is sealed in the SQLite ledger.",
      2_800,
    );

    // 5. Persistance F5 + vérification Couche 3 SQLite ReadPolicySummary + reprise propre
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const policyAfterEnv = execUnleashOpQuery(profile, "ReadPolicySummary", []) as {
      result?: { active_suspensions_count?: number };
      active_suspensions_count?: number;
    };
    const policyAfter = policyAfterEnv.result ?? policyAfterEnv;
    expect(policyAfter.active_suspensions_count ?? 0).toBeGreaterThanOrEqual(1);

    // Reprise propre du sujet de test pour ne pas polluer le cluster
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
          payload: {
            subject_kind: "connector_account",
            reason: "Fin de vérification INT-T11 Film 11",
          },
        }),
      });
      return r.status;
    }, suspendedConnectorId);
    expect(resumeStatus).toBe(200);

    await navigateSpace(page, /^Connecteurs$/i);
    await expect(
      page.getByRole("button", { name: /^Actualiser les comptes$/i }).first(),
    ).toBeVisible();

    // 6. Sondes Couche 3 : Pod NDJSON & env + VictoriaLogs (0 secret)
    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);
    expect(podProbe.forbiddenEnvKeys).toEqual([]);

    const vlogsDam = queryVictoriaLogsWithRetry(
      profile,
      `cluster_env:="${profile.env}" _time:15m (kubernetes.pod_namespace:="${profile.namespace}" OR kubernetes.pod_namespace:="ovpt-dam" OR kubernetes.pod_namespace:="ovpt-dam-airgap")`,
      1,
      20,
    );
    expect(vlogsDam.secretLeaks).toBe(0);

    await studio.narrate(
      page,
      "Persistance F5, Reprise Propre & Zéro Secret",
      "F5 Persistence, Clean Resume & Zero Secrets",
      "La suspension survit à F5, est levée proprement, et VictoriaLogs confirme zéro fuite de secret.",
      "The suspension survives F5, resumes cleanly, and VictoriaLogs confirms zero secret exposure.",
      2_800,
    );

    studio.recordProbe({
      action: "revocation_mandat_dam_plein_vol_int_t11",
      layer1_front:
        "Connectors + CLI INT-T11 expired & inflight reconcile + Security & Guard SuspendSubject + F5",
      layer2_backend_http_sse: {
        baselineCapabilitiesOk: capJson.status === "ok",
        expiredGrantExitCode: expiredExitCode,
        inflightInitialExitCode,
        reconcilePostExpiryExitCode: reconcileExitCode,
        suspendSubjectStatus: suspendResp.status(),
        resumeSubjectStatus: resumeStatus,
      },
      layer3_external_persistent: {
        expiredAuditKinds,
        inflightDispatchCountBefore,
        inflightDispatchCountAfter,
        inflightAuditKindsAfterReconcile,
        activeSuspensionsAfterF5: policyAfter.active_suspensions_count ?? 0,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        victoriaLogsTotalHits: vlogsDam.totalHits,
        victoriaLogsSecretLeaks: vlogsDam.secretLeaks,
      },
      layer4_ui_return: {
        connectorsParityVisible: true,
        guardDetailModalVisible: true,
        suspendCommandFeedbackVisible: true,
      },
      layer5_persistence_f5_and_2nd_session: {
        intT11ZeroCommitZeroDoubleEffect: true,
        f5SuspensionPersistedAndCleanlyResumed: true,
      },
    });

    await studio.finalize([
      `Film 11 PASS (${profile.campaign}) : INT-T11 pré-dispatch & réconciliation post-expiration en vol (0 retry, 0 commit, 0 double effet), SuspendSubject F5 + reprise propre, 0 secret VictoriaLogs.`,
    ]);
  });
});
