// SPDX-License-Identifier: Apache-2.0
/**
 * Film 03 — Interconnexion Unleash ↔ OVPT-DAM (`INT-015` & `grant_id`, Standard v5.3).
 * Promu de `e2e/pass5/05-dam-connector-int015-int-t11-live.spec.ts` + `e2e/pass5/04-all-12-spaces-100pct-buttons-and-guard-suspend.spec.ts`.
 *
 * Preuves 5 couches (`qa-cloud` vidéo 1080p FR+EN / `dev-cloud` probes only) :
 * - Isolation K8s stricte : `Secret/unleash-dam-bridge` monté en tmpfs `0400` UNIQUEMENT dans `unleashd`,
 *   `0` montage dans `unleash-web`, `0` `envFrom` générique (`INV-052`), `0` SMB, `0` credential S3.
 * - Appel live mTLS + signature `RFC 9421` Ed25519 vers `ovpt-dam:3443` via `unleash --json dam capabilities`
 *   (`status: "ok"`, `response_signature_verified: true`, contrat `ovpt.dam-unleash.v1`).
 * - Parcours UI réel : projet mandaté DAM, espace `Connecteurs` (`ListConnectorAccounts` 200),
 *   tiroir de parité `PAR-SETTINGS-02` (`PAR-SETTINGS-01` = 0), `Paramètres > Sécurité & Garde`.
 * - Persistance F5 + SQLite `ListProjects` + NDJSON pod (`0` invalide, `0` secret) + VictoriaLogs (`0` secret).
 */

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
  selectAndVerifyProjectInTopBar,
  UserJourneyStudio,
  waitUnleashConnected,
} from "./studio";

test.describe("User Journey 03 — Interconnexion Unleash ↔ OVPT-DAM (INT-015 & grant_id)", () => {
  test("Isolation unleashd-only 0400 + mTLS RFC 9421 capabilities + Connecteurs PAR-SETTINGS-02 + F5", async ({
    browser,
  }) => {
    test.setTimeout(300_000);
    const profile = loadActiveProfile();

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "03-interconnexion-unleash-dam-int015-grant-id",
      profile,
      allowExternalNetwork: profile.profile === "cloud",
      story: {
        category: "qualif+demo",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass5/05-dam-connector-int015-int-t11-live.spec.ts + e2e/pass5/04-all-12-spaces-100pct-buttons-and-guard-suspend.spec.ts",
        title_fr: "03 — Interconnexion Unleash ↔ OVPT-DAM : Pont mTLS INT-015 & Mandat grant_id",
        title_en: "03 — Unleash ↔ OVPT-DAM Integration: mTLS INT-015 Bridge & grant_id Mandate",
        persona_fr: "Camille Laurent — Archiviste Numérique, Maison Valmont",
        persona_en: "Camille Laurent — Digital Archivist, Maison Valmont",
        promise_fr:
          "Connecter Unleash à OVPT-DAM en mode zéro-secret : clés PKI isolées en tmpfs 0400 dans unleashd uniquement, appels mTLS signés RFC 9421 Ed25519, zéro SMB/S3 et espace Connecteurs gouverné.",
        promise_en:
          "Connect Unleash to OVPT-DAM with zero secrets exposed: PKI keys isolated in 0400 tmpfs inside unleashd only, RFC 9421 Ed25519 signed mTLS calls, zero SMB/S3, and governed Connectors UI.",
        magic_moments_fr: [
          "Isolation K8s prouvée : clés dam-bridge montées 0400 uniquement dans unleashd, 0 accès côté unleash-web",
          "Appel live mTLS + RFC 9421 Ed25519 capabilities vers ovpt-dam:3443 avec signature réponse vérifiée",
          "Projet mandaté DAM créé dans Unleash avec espace Connecteurs et parité PAR-SETTINGS-02 vérifiée",
          "Persistance F5 confirmée en SQLite avec 0 secret dans les logs NDJSON et VictoriaLogs",
        ],
        magic_moments_en: [
          "K8s isolation proven: dam-bridge keys mounted 0400 in unleashd only, zero access in unleash-web",
          "Live mTLS + RFC 9421 Ed25519 capabilities call to ovpt-dam:3443 with verified response signature",
          "Mandated DAM project created in Unleash with Connectors space and PAR-SETTINGS-02 parity verified",
          "F5 persistence confirmed in SQLite with zero secrets in NDJSON logs and VictoriaLogs",
        ],
        limits_tested_fr: [
          "Zéro montage SMB, zéro credential S3, zéro envFrom générique sur unleashd (INV-052)",
          "Zéro montage ni variable DAM exposée au conteneur frontal unleash-web",
          "Vérification cryptographique Ed25519 obligatoire des réponses DAM avant interprétation",
        ],
        limits_tested_en: [
          "Zero SMB mounts, zero S3 credentials, zero generic envFrom on unleashd (INV-052)",
          "Zero DAM volume mounts or environment variables exposed to the unleash-web frontend container",
          "Mandatory Ed25519 cryptographic verification of DAM responses before interpretation",
        ],
        connected_products: ["unleash", "ovpt-dam", "keycloak-sso"],
      },
    });

    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");

    // 1. Audit K8s Couche 3 : isolation unleashd-only tmpfs 0400, 0 montage unleash-web, 0 SMB/S3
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
        volumes?: Array<{ name: string; secret?: { secretName?: string } }>;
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
    // INV-052 : 0 envFrom générique sur unleashd ; variables DAM injectées explicitement par configMapKeyRef
    expect((unleashdC?.envFrom ?? []).length).toBe(0);
    const damConfigEnvCount = (unleashdC?.env ?? []).filter(
      (e) => e.valueFrom?.configMapKeyRef?.name === "unleash-dam-bridge-config",
    ).length;
    expect(damConfigEnvCount).toBeGreaterThanOrEqual(8);

    // unleash-web : ZERO montage dam-bridge, ZERO variable unleash-dam-bridge-config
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

    // Zéro montage SMB / CIFS et zéro credential S3 dans le pod Unleash
    const allMountsAndEnvNames = [
      ...(unleashdC?.volumeMounts ?? []).map((m) => `${m.name}:${m.mountPath}`),
      ...(unleashWebC?.volumeMounts ?? []).map((m) => `${m.name}:${m.mountPath}`),
      ...(unleashdC?.env ?? []).map((e) => e.name),
      ...(unleashWebC?.env ?? []).map((e) => e.name),
    ];
    const forbiddenStorageHits = allMountsAndEnvNames.filter((item) =>
      /(smb|cifs|aws_access_key|aws_secret_access_key|s3_secret|minio_secret)/i.test(item),
    );
    expect(forbiddenStorageHits).toEqual([]);

    // Vérifier permissions 0400 sur les clés PKI tmpfs dans unleashd + variables contrat INT-015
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
    expect(capRes.status, `unleash dam capabilities failed: ${capRes.stderr}`).toBe(0);
    const capJson = JSON.parse(capRes.stdout) as {
      status?: string;
      dam_url?: string;
      key_id?: string;
      response_signature_verified?: boolean;
      capabilities?: {
        contract?: string;
        kind?: string;
        peer_id?: string;
        capabilities?: string[];
      };
    };
    expect(capJson.status).toBe("ok");
    expect(capJson.response_signature_verified).toBe(true);
    expect(capJson.capabilities?.contract).toBe("ovpt.dam-unleash.v1");
    expect(capJson.capabilities?.kind).toBe("unleash");

    // 3. Parcours UI enregistré : connexion SSO -> projet mandaté DAM -> Connecteurs + PAR-SETTINGS-02
    const { page } = await studio.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await studio.narrate(
      page,
      "Pont DAM INT-015 Isolé dans unleashd",
      "INT-015 DAM Bridge Isolated in unleashd",
      "Camille se connecte : les clés mTLS/Ed25519 DAM restent isolées 0400 dans unleashd, zéro SMB/S3.",
      "Camille signs in: DAM mTLS/Ed25519 keys stay isolated 0400 inside unleashd with zero SMB/S3.",
      2_800,
    );

    const projectName = `e2e-${studio.runId}-Mandat-DAM-INT015`;
    await navigateSpace(page, /^Vue d[’']ensemble$/i);
    await page
      .getByRole("button", { name: /^Nouveau projet$/i })
      .first()
      .click();
    const nameInput = page.getByLabel(/Nom du projet/i).first();
    await expect(nameInput).toBeVisible({ timeout: 15_000 });
    await studio.typeHuman(page, nameInput, projectName);
    const [projResp] = await Promise.all([
      page.waitForResponse((r) => r.url().includes("/api/v1/command/CreateProject")),
      page
        .getByRole("button", { name: /^Créer le projet$/i })
        .first()
        .click(),
    ]);
    expect(projResp.status()).toBe(200);
    await selectAndVerifyProjectInTopBar(page, projectName);

    await studio.narrate(
      page,
      "Projet Mandaté DAM Créé (grant_id)",
      "Mandated DAM Project Created (grant_id)",
      "Le projet de collecte documentaire mandatée est actif : chaque action DAM est bornée par grant_id.",
      "The mandated archival project is active: every DAM action is strictly bounded by a grant_id.",
      2_800,
    );

    // 4. Espace Connecteurs : actualisation live + tiroir parité PAR-SETTINGS-02
    await navigateSpace(page, /^Connecteurs$/i);
    const refreshAccountsBtn = page
      .getByRole("button", { name: /^Actualiser les comptes$/i })
      .first();
    await expect(refreshAccountsBtn).toBeEnabled();
    const [connectorsResp] = await Promise.all([
      page.waitForResponse((res) => res.url().includes("/api/v1/query/ListConnectorAccounts")),
      refreshAccountsBtn.click(),
    ]);
    expect(connectorsResp.status()).toBe(200);

    await studio.narrate(
      page,
      "Capacités DAM Signées RFC 9421 Vérifiées",
      "RFC 9421 Signed DAM Capabilities Verified",
      "L'appel mTLS vers ovpt-dam:3443 confirme ovpt.dam-unleash.v1 avec signature Ed25519 vérifiée.",
      "The live mTLS call to ovpt-dam:3443 confirms ovpt.dam-unleash.v1 with verified Ed25519 signature.",
      2_800,
    );

    const paritySummary = page.locator("details.space-parity-drawer > summary").first();
    await expect(paritySummary).toBeVisible({ timeout: 15_000 });
    await paritySummary.click();
    await expect(page.getByText("PAR-SETTINGS-02").first()).toBeVisible({ timeout: 10_000 });
    await expect(page.getByText("PAR-SETTINGS-01")).toHaveCount(0);

    await studio.narrate(
      page,
      "Parité PAR-SETTINGS-02 & Zéro Clé dans unleash-web",
      "PAR-SETTINGS-02 Parity & Zero Key in unleash-web",
      "Le tiroir de parité expose PAR-SETTINGS-02 pendant que unleash-web n'a aucun montage dam-bridge.",
      "The parity drawer exposes PAR-SETTINGS-02 while unleash-web holds zero dam-bridge mounts.",
      2_800,
    );

    // 5. Paramètres > Sécurité & Garde : contrôle d'isolation et de garde temps réel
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
      "Gouvernance & Isolation Vérifiées en Direct",
      "Live Governance & Isolation Inspection",
      "Dans Sécurité & Garde, Camille vérifie les politiques de protection qui encadrent les connecteurs.",
      "In Security & Guard, Camille inspects the live protection policies governing every connector.",
      2_600,
    );

    await page.keyboard.press("Escape");
    await expect(guardModal).toHaveCount(0);

    // 6. Persistance F5 + retour sur Connecteurs avec le projet mandaté
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, projectName);
    await navigateSpace(page, /^Connecteurs$/i);
    await expect(
      page.getByRole("button", { name: /^Actualiser les comptes$/i }).first(),
    ).toBeVisible();

    await studio.narrate(
      page,
      "Persistance F5 & Projet Confirmé en SQLite",
      "F5 Persistence & Project Confirmed in SQLite",
      "Après F5, le projet mandaté DAM reste sélectionné et persisté dans le registre SQLite d'unleashd.",
      "After an F5 reload, the mandated DAM project remains selected and persisted in unleashd SQLite.",
      2_600,
    );

    // 7. Sondes Couche 3 : SQLite ListProjects + Pod NDJSON/env + VictoriaLogs (0 secret)
    const listed = execUnleashOpQuery(profile, "ListProjects");
    expect(JSON.stringify(listed)).toContain(projectName);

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
      "Audit VictoriaLogs & NDJSON : Zéro Secret Exposé",
      "VictoriaLogs & NDJSON Audit: Zero Secrets Exposed",
      "Les journaux Unleash et OVPT-DAM dans VictoriaLogs confirment zéro fuite de clé ou de secret.",
      "Unleash and OVPT-DAM logs in VictoriaLogs confirm zero private key or credential leaks.",
      2_600,
    );

    studio.recordProbe({
      action: "interconnexion_unleash_dam_int015_grant_id",
      layer1_front: `CreateProject (${projectName}) + Connectors PAR-SETTINGS-02 + Guard inspect + F5`,
      layer2_backend_http_sse: {
        createProjectStatus: projResp.status(),
        listConnectorAccountsStatus: connectorsResp.status(),
        damCapabilitiesExitCode: capRes.status,
        damContract: capJson.capabilities?.contract ?? null,
        damResponseSignatureVerified: capJson.response_signature_verified === true,
      },
      layer3_external_persistent: {
        pod: podProbe.pod,
        unleashdDamBridgeMounted0400: true,
        unleashdEnvFromCount: 0,
        damConfigEnvCount,
        unleashWebZeroDamAccess: true,
        zeroSmbZeroS3: forbiddenStorageHits.length === 0,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        victoriaLogsTotalHits: vlogsDam.totalHits,
        victoriaLogsSecretLeaks: vlogsDam.secretLeaks,
      },
      layer4_ui_return: {
        connectorsSpaceHealthy: true,
        parityParSettings02Visible: true,
        parityParSettings01Hidden: true,
        guardDetailModalInspected: true,
      },
      layer5_persistence_f5_and_2nd_session: {
        f5ProjectPersisted: true,
        sqliteListProjectsContainsMandatedProject: true,
      },
    });

    await studio.finalize([
      `Film 03 PASS (${profile.campaign}) : INT-015 isolation unleashd-only 0400 (0 unleash-web, 0 SMB/S3), mTLS+RFC9421 capabilities vérifié Ed25519, Connecteurs PAR-SETTINGS-02, projet mandaté F5 & 0 secret VictoriaLogs.`,
    ]);
  });
});
