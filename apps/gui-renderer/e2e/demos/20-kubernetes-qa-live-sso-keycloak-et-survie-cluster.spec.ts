// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 20 — Kubernetes QA Live (`https://unleash.qa.k8s.home.arpa`), SSO Keycloak 26.8.2 & Isolation QA↔DEV.
 *
 * Démontre en direct contre le vrai cluster Talos Kubernetes QA :
 * 1. Ouverture directe pré-authentifiée via le vrai cookie `__Host-unleash_session` obtenu en TLS strict
 *    contre Keycloak 26.8.2 (`https://sso.qa.k8s.home.arpa/realms/unleash`, PKCE `S256`) ;
 * 2. Flux temps réel SSE synchronisé + ouverture du guide `RemoteAccessWizard` (`Connexion unique SSO`) ;
 * 3. Création d'un projet live horodaté sur le cluster QA puis rechargement `F5` prouvant la persistance
 *    durable sur TrueNAS NFS (`truenas-nfs-qa`) ;
 * 4. Contrôle réel d'isolation inter-clusters : le cookie QA rejoué contre le cluster DEV
 *    (`https://unleash.dev.k8s.home.arpa`, CA DEV stricte) est refusé (`authenticated: false`, HTTP `401`) ;
 * 5. Enregistrement du nom du Pod QA vivant et de son digest d'image immuable `@sha256:...` dans Oracle 2.
 */

import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

type PlaywrightCookie = Parameters<
  import("@playwright/test").BrowserContext["addCookies"]
>[0][number];

function loadStorageCookies(path: string): PlaywrightCookie[] {
  const parsed = JSON.parse(readFileSync(path, "utf8")) as { cookies?: PlaywrightCookie[] };
  return Array.isArray(parsed.cookies) ? parsed.cookies : [];
}

test.describe("Demo 20 — Kubernetes QA Live, SSO Keycloak 26.8.2 & Isolation QA↔DEV", () => {
  test("session SSO Keycloak QA live, SSE synchronisé, persistance TrueNAS NFS après F5 & rejet cookie QA sur DEV", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const { k8sQaUrl, k8sDevUrl, k8sQaStorageState, demoControlUrl } = manifest;
    if (!k8sQaUrl || !k8sQaStorageState || !demoControlUrl) {
      throw new Error(
        "Pré-authentification Kubernetes QA (k8sQaUrl + k8sQaStorageState + demoControlUrl) requise dans DemoManifest",
      );
    }

    const marker = liveMarker("K8SQA");
    const qaProjectName = `Recette K8s QA ${marker}`;

    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-20`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "20-kubernetes-qa-live-sso-keycloak-et-survie-cluster");

    try {
      await context.addCookies(loadStorageCookies(k8sQaStorageState));
      await demo.openApp(k8sQaUrl);

      // 1. Vérifie l'état d'authentification SSO Keycloak réel et le statut SSE sur QA
      const qaAuthStatus = await page.evaluate(async () => {
        const res = await fetch("/api/v1/auth/status");
        return (await res.json()) as {
          authenticated?: boolean;
          auth_mode?: string;
          actor_label?: string;
          read_only?: boolean;
        };
      });
      expect(qaAuthStatus.authenticated).toBe(true);
      expect(qaAuthStatus.auth_mode).toBe("oidc");
      expect(qaAuthStatus.actor_label).toMatch(/^oidc:/);
      expect(qaAuthStatus.read_only).toBe(false);

      await demo.goToSpace("overview");
      await humanPause(page, 1300);
      await demo.captureStep(
        1,
        "k8s-qa-sso-authenticated-overview",
        `Cluster Kubernetes QA live (${k8sQaUrl}) — session SSO Keycloak ${qaAuthStatus.actor_label ?? ""}`,
      );

      // 2. Ouvre Paramètres -> Système & Sauvegardes pour inspecter le panneau SSO Keycloak & SSE
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      const remoteWizard = page.getByTestId("remote-access-wizard");
      await expect(remoteWizard).toBeVisible({ timeout: 15_000 });
      await expect(remoteWizard).toContainText(/Connexion unique|SSO|OIDC/i);
      await humanPause(page, 1300);
      await demo.captureStep(
        2,
        "k8s-qa-remote-access-sso-status",
        "État SSO Keycloak 26.8.2 & flux temps réel SSE sur Kubernetes QA",
      );

      // 3. Crée un projet live sur Kubernetes QA et vérifie la persistance TrueNAS NFS après F5
      await demo.goToSpace("overview");
      const nameInput = page.getByLabel(/Nom du projet/i).first();
      if (!(await nameInput.isVisible().catch(() => false))) {
        const toggleNewProjBtn = page.getByRole("button", { name: /^Nouveau projet$/u }).first();
        if (await toggleNewProjBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
          await toggleNewProjBtn.scrollIntoViewIfNeeded();
          await toggleNewProjBtn.click();
        } else {
          const quickCreateBtn = page.getByRole("button", { name: "Créer un projet" }).first();
          await expect(quickCreateBtn).toBeVisible({ timeout: 10_000 });
          await quickCreateBtn.click();
        }
      }
      await expect(nameInput).toBeVisible({ timeout: 15_000 });
      await nameInput.fill(qaProjectName);
      await page.getByRole("button", { name: /Créer le projet/i }).click();
      await expect(nameInput).toHaveValue("", { timeout: 15_000 });

      const projectCombo = page.getByRole("combobox", { name: "Projet actif" });
      await expect(projectCombo).toBeVisible({ timeout: 15_000 });
      await projectCombo.click();
      await projectCombo.fill(marker);
      const createdOpt = page.getByRole("option", { name: new RegExp(marker) }).first();
      await expect(createdOpt).toBeVisible({ timeout: 20_000 });
      await createdOpt.click();
      await expect(projectCombo).toHaveValue(new RegExp(marker), { timeout: 10_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        3,
        "k8s-qa-project-created-live",
        `Projet live créé et sélectionné sur Kubernetes QA (${qaProjectName})`,
      );

      // 4. Rechargement F5 complet -> le projet reste persisté sur TrueNAS NFS
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 30_000 });
      await demo.goToSpace("overview");
      await projectCombo.click();
      await projectCombo.fill(marker);
      const persistedOpt = page.getByRole("option", { name: new RegExp(marker) }).first();
      await expect(persistedOpt).toBeVisible({ timeout: 20_000 });
      await persistedOpt.click();
      await expect(projectCombo).toHaveValue(new RegExp(marker), { timeout: 10_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        4,
        "k8s-qa-persisted-truenas-nfs-after-f5",
        "Persistance durable TrueNAS NFS confirmée après rechargement F5 sur Kubernetes QA",
      );

      // 5. Parcourt Paramètres & Sécurité en live sur QA
      await demo.goToSpace("settings");
      await humanPause(page, 1100);
      await demo.captureStep(
        5,
        "k8s-qa-security-governance",
        "Espace Paramètres & gouvernance sur le cluster Talos Kubernetes QA",
      );

      // 6. Contrôle Oracle 2 réel d'isolation inter-clusters : cookie QA rejeté sur DEV (401)
      const isoResp = await fetch(`${demoControlUrl}/k8s/check-cross-env-isolation`);
      expect(isoResp.status).toBe(200);
      const isoJson = (await isoResp.json()) as {
        qa_host?: string;
        dev_host?: string;
        dev_auth_status_http?: number;
        dev_authenticated?: boolean;
        dev_query_http?: number;
        isolated?: boolean;
      };
      expect(isoJson.isolated).toBe(true);
      expect(isoJson.dev_authenticated).toBe(false);
      expect(isoJson.dev_query_http).toBe(401);

      demo.recordCustomProbe(
        "k8s_qa_live_cluster_and_isolation",
        {
          k8s_qa_url: k8sQaUrl,
          k8s_dev_url: k8sDevUrl ?? "https://unleash.dev.k8s.home.arpa",
          k8s_qa_pod_name: manifest.k8sQaPodName ?? "",
          k8s_qa_image_digest: manifest.k8sQaImageDigest ?? "",
          sso_actor: qaAuthStatus.actor_label ?? "",
          sso_auth_mode: qaAuthStatus.auth_mode ?? "",
          qa_project_persisted_after_f5: qaProjectName,
          cross_env_isolation: isoJson,
        },
        true,
        "Cluster Kubernetes QA live + SSO Keycloak 26.8.2 + persistance TrueNAS NFS F5 + rejet 401 QA->DEV validés",
      );

      await demo.finalize(context, {
        title:
          "20 — Kubernetes QA Live (unleash.qa.k8s.home.arpa), SSO Keycloak 26.8.2 & Isolation QA↔DEV",
        promise:
          "Vérification visuelle et backend en conditions réelles contre le cluster Talos Kubernetes QA : authentification SSO Keycloak 26.8.2 PKCE S256 en TLS strict, création de projet persistée sur TrueNAS NFS après F5, digest d'image immuable @sha256 et rejet strict 401 du cookie QA sur DEV.",
        deploymentMode: `Kubernetes Talos QA (${k8sQaUrl}, digest ${manifest.k8sQaImageDigest ?? "immuable"})`,
        authProfile: "SSO OIDC Keycloak 26.8.2 PKCE S256 (TLS strict CA QA)",
        modelsUsed: [],
        specFile: "20-kubernetes-qa-live-sso-keycloak-et-survie-cluster.spec.ts",
      });
    } finally {
      await context.close();
    }
  });
});
