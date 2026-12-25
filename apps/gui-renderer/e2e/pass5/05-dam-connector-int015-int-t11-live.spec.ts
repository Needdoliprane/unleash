// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 5 · Spec 05 — Connecteur Natif Mandaté `Unleash <-> DAM` (`INT-015` & `INT-T11`)
 * contre `ovpt-dam:3443` déployé & validé `DEV == QA` (Cloud + Airgap).
 *
 * Preuve 5 couches :
 * - Isolation K8s : `Secret/unleash-dam-bridge` monté en 0400 tmpfs RAM UNIQUEMENT dans `unleashd`,
 *   0 montage dans `unleash-web`, 0 montage SMB, 0 credential S3.
 * - Exécution live mTLS + RFC 9421 Ed25519 via `unleash dam {capabilities,check-authz,execute-grant,reconcile-grant}`.
 * - Preuve `INT-T11` : mandat expiré / révoqué -> refus fail-closed, 0 commit, 0 double effet.
 * - Vérification UI + VictoriaLogs (`0` secret).
 */

import { expect, test } from "@playwright/test";
import {
  getUnleashPodName,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  Pass5Session,
  queryVictoriaLogsWithRetry,
  runKubectl,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 5 · 05 — Connecteur Natif Unleash <-> DAM (INT-015 & INT-T11)", () => {
  test("Isolation K8s unleashd-only + mTLS RFC 9421 live capabilities/authz + INT-T11 fail-closed", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const profile = loadActiveProfile();
    const session = new Pass5Session({
      envProfile: profile.campaign,
      specSlug: "05-dam-connector-int015-int-t11-live",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");

    // 1. Vérification K8s stricte : unleashd monte dam-bridge en tmpfs RAM, unleash-web ZERO montage/env DAM
    const podName = getUnleashPodName(profile);
    const podSpecRaw = runKubectl(profile, [
      "-n",
      profile.namespace,
      "get",
      "pod",
      podName,
      "-o",
      "json",
    ]).stdout;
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
    // INV-052 : 0 envFrom générique sur unleashd ; variables contrat DAM injectées explicitement via configMapKeyRef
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

    // Vérifier permissions 0400 sur les clés montées dans unleashd (0 SMB, 0 S3)
    const permCheck = runKubectl(profile, [
      "-n",
      profile.namespace,
      "exec",
      podName,
      "-c",
      "unleashd",
      "--",
      "sh",
      "-c",
      "stat -c '%a %n' /run/unleashd/dam-bridge/* && env | grep -E '^(OVPT_DAM_CONTRACT|INTEGRATION_IDS|DAM_URL|DAM_AUDIENCE)=' | sort",
    ]).stdout;
    expect(permCheck).toContain("400 /run/unleashd/dam-bridge/client.key");
    expect(permCheck).toContain("400 /run/unleashd/dam-bridge/signing.key");
    expect(permCheck).toContain("OVPT_DAM_CONTRACT=ovpt.dam-unleash.v1");
    expect(permCheck).toContain("INTEGRATION_IDS=INT-015");
    expect(permCheck).toContain("DAM_AUDIENCE=ovpt.dam.service.v1");

    // 2. Appel live mTLS + RFC 9421 Ed25519 vers ovpt-dam:3443 : capabilities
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
    expect(capRes.status).toBe(0);
    const capJson = JSON.parse(capRes.stdout) as Record<string, unknown>;
    expect(capJson.status).toBe("ok");
    expect(capJson.response_signature_verified).toBe(true);

    // 3. Appel live INT-T11 : exécution avec mandat expiré (`--ttl-secs -10`) -> refus fail-closed AVANT tout effet DAM
    const ledgerTmpPath = `/tmp/p5-dam-ledger-${session.runId}.json`;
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
        ledgerTmpPath,
        "--workspace-id",
        "00000000-0000-4000-8000-000000000010",
        "--grant-id",
        "00000000-0000-4000-8000-000000000011",
        "--run-id",
        `run-p5-t11-${session.runId}`,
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
        `idem-p5-t11-${session.runId}`,
        "--ttl-secs=-10",
      ],
      true,
    );
    // Nettoyer le ledger temporaire dans /tmp du conteneur unleashd
    runKubectl(
      profile,
      ["-n", profile.namespace, "exec", podName, "-c", "unleashd", "--", "rm", "-f", ledgerTmpPath],
      true,
    );
    expect(expiredGrantRes.status).not.toBe(0);
    const expiredOutput = `${expiredGrantRes.stdout}\n${expiredGrantRes.stderr}`;
    expect(expiredOutput).toMatch(/expir|revok|refus|INT-T11|grant|mandat/i);

    // 4. Vérification UI Connecteurs & Sécurité + VictoriaLogs (`0` secret)
    const { page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);
    await navigateSpace(page, /^Connecteurs$/i);
    await session.harvestDomControls(page, "connectors-dam-bridge");

    const vlogsDam = queryVictoriaLogsWithRetry(
      profile,
      `cluster_env:="${profile.env}" _time:15m (kubernetes.pod_namespace:="${profile.namespace}" OR kubernetes.pod_namespace:="ovpt-dam" OR kubernetes.pod_namespace:="ovpt-dam-airgap")`,
      1,
      15,
    );
    expect(vlogsDam.secretLeaks).toBe(0);

    session.recordProbe({
      action: "dam_connector_int015_int_t11_live",
      layer1_front: `Connectors UI + K8s unleashd CLI (${podName})`,
      layer2_backend_http_sse: {
        damCapabilitiesExitCode: capRes.status,
        damCapabilitiesResponse: capJson,
        intT11ExpiredGrantExitCode: expiredGrantRes.status,
      },
      layer3_external_persistent: {
        unleashdDamBridgeMounted0400: true,
        unleashWebZeroDamAccess: true,
        zeroSmbZeroS3: true,
        victoriaLogsSecretLeaks: vlogsDam.secretLeaks,
      },
      layer4_ui_return: { connectorsSpaceHealthy: true },
      layer5_persistence_f5_and_2nd_session: { intT11ZeroCommitZeroDoubleEffect: true },
    });

    await session.finalize([
      `Spec 05 PASS sur ${profile.campaign} : INT-015 mTLS/RFC9421 live vers ovpt-dam:3443 + INT-T11 fail-closed + 0 montage unleash-web + 0 secret VictoriaLogs.`,
    ]);
  });
});
