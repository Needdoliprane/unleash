// SPDX-License-Identifier: Apache-2.0
import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

function loadStorageCookies(storagePath: string) {
  const raw = JSON.parse(readFileSync(storagePath, "utf8")) as {
    cookies?: Array<{
      name: string;
      value: string;
      domain: string;
      path: string;
      expires: number;
      httpOnly: boolean;
      secure: boolean;
      sameSite: "Strict" | "Lax" | "None";
    }>;
  };
  return raw.cookies ?? [];
}

test.describe("Palier 3 — Chaîne complète Entreprise E2E (N+2/N+1/N, 5/50, multi-branches, rapports & isolation A↔B)", () => {
  test("valide gouvernance multi-agents, jauge 5/50, workflow avancé multi-branches, rapports et isolation Entreprise A vs B", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const { secondaryUrlA, secondaryUrlB, secondaryStorageA, secondaryStorageB } = manifest;
    if (!secondaryUrlA || !secondaryUrlB || !secondaryStorageA || !secondaryStorageB) {
      throw new Error("URLs et storageState secondaires requis dans DemoManifest");
    }
    const demo = new DemoSession(page, "level-3-complet-entreprise-e2e");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });

      // 1. Agents N+2 / N+1 / N avec rôles nommés lisibles + délégation
      await demo.goToSpace("agents");
      await expect(page.getByText(/N\+2/).first()).toBeVisible({ timeout: 15_000 });
      await expect(page.getByText(/orchestrateur-finops|auditeur-finops/i).first()).toBeVisible({
        timeout: 10_000,
      });
      await humanPause(page, 1000);
      await demo.captureStep(
        1,
        "tier3-agents-hierarchy",
        "Palier 3 — hiérarchie N+2 / N+1 / N avec rôles nommés",
      );

      // 2. GuardPort v1.1 + Budgets & Capacité globale 5/50
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Sécurité & Garde" }).click();
      await expect(page.getByText(/AI-Guard/i).first()).toBeVisible({ timeout: 10_000 });
      await page.getByRole("tab", { name: "Budgets & Capacité" }).click();
      await expect(page.getByTestId("capacity-gauge-chart")).toBeVisible({ timeout: 10_000 });
      await expect(page.getByTestId("budget-allocation-chart")).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 1000);
      await demo.captureStep(
        2,
        "tier3-capacity-budgets",
        "Palier 3 — GuardPort v1.1, capacité globale 5/50 et budgets par projet",
      );

      // 3. Workflow Avancé multi-branches parallèles -> Dry-Run -> Export JSON propre
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();
      const loadTier3Btn = page.getByTestId("tier-preset-load-tier-3-avance");
      await expect(loadTier3Btn).toBeEnabled({ timeout: 15_000 });
      await loadTier3Btn.click();

      const summary = page.getByTestId("workflow-scale-summary");
      await expect(summary).toContainText("7 actions", { timeout: 15_000 });
      await expect(summary).toContainText("2 (1 bloc)");

      await page.getByTestId("workflow-dry-run-button").click();
      const dryRunCard = page.getByTestId("workflow-dry-run-card");
      await expect(dryRunCard).toContainText(/Prêt pour exécution/i, { timeout: 15_000 });
      await page.getByTestId("workflow-export-json").click();
      await expect(page.getByTestId("workflow-workbench-notice")).toContainText(/Export JSON/i);
      await humanPause(page, 1000);
      await demo.captureStep(
        3,
        "tier3-parallel-dry-run",
        "Palier 3 — workflow Avancé multi-branches validé en Dry-Run & export JSON",
      );

      // 4. Rapports & comparaison snapshot
      await demo.goToSpace("reports");
      const createReportBtn = page.getByRole("button", { name: "Créer un rapport" });
      await expect(createReportBtn).toBeEnabled({ timeout: 10_000 });
      await createReportBtn.click();
      await expect(page.getByText(/Rapport du projet/i).first()).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1000);
      await demo.captureStep(
        4,
        "tier3-reports-audit",
        "Palier 3 — génération de rapport structuré du projet",
      );

      // 5. Preuve réelle d'isolation Entreprise A (:17434) vs Entreprise B (:17435)
      await context.clearCookies();
      await context.addCookies(loadStorageCookies(secondaryStorageA));
      await demo.openApp(secondaryUrlA);
      await demo.goToSpace("overview");
      await expect(page.getByRole("combobox", { name: "Projet actif" })).toHaveValue(/Astérive/, {
        timeout: 15_000,
      });
      await expect(page.locator("body")).not.toContainText("Béryl");
      await humanPause(page, 1100);
      await demo.captureStep(
        5,
        "tier3-org-a-isolated",
        "Palier 3 — Entreprise A (:17434) : données Astérive isolées",
      );

      await context.clearCookies();
      await context.addCookies(loadStorageCookies(secondaryStorageB));
      await demo.openApp(secondaryUrlB);
      await demo.goToSpace("overview");
      await expect(page.getByRole("combobox", { name: "Projet actif" })).toHaveValue(/Béryl/, {
        timeout: 15_000,
      });
      await expect(page.locator("body")).not.toContainText("Astérive");
      await humanPause(page, 1100);
      await demo.captureStep(
        6,
        "tier3-org-b-isolated",
        "Palier 3 — Entreprise B (:17435) : données Béryl strictement isolées",
      );
    } finally {
      await demo.finalize(context, {
        title:
          "Palier 3 — Chaîne complète Entreprise E2E (Gouvernance, Multi-branches & Isolation)",
        promise:
          "Vérifier la chaîne Entreprise de bout en bout : hiérarchie N+2/N+1/N, capacité 5/50, workflow multi-branches, rapports audités et isolation réelle Astérive ↔ Béryl.",
        deploymentMode: "Multi-instances isolées (:17434 / :17435) + daemon hôte",
        authProfile: "none + OIDC pré-authentifié",
        modelsUsed: ["Déterministe + gouvernance"],
        specFile: "apps/gui-renderer/e2e/demos/level-3-complet-entreprise-e2e.spec.ts",
      });
    }
  });
});
