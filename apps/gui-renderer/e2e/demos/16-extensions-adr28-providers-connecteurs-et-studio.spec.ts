// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 16 — Extensions ADR-28 (Google Gemini, vLLM/Self-Hosted, Garde-Fou En-têtes Secrets),
 * Coffre de Secrets Zero-Secret Web, Budgets & Capacité `5/50` et Accès Distant.
 */

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 16 — Extensions ADR-28 (Gemini / Self-Hosted), Coffre Secrets & Budgets 5/50", () => {
  test("catalogue Google Gemini & vLLM mTLS, blocage en-tête secret x-goog-api-key, coffre Zero-Secret, capacité 5->8->5 & F5", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-16`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "16-extensions-adr28-providers-connecteurs-et-studio");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      await demo.goToSpace("settings");

      // 1. Wizard ADR-28 : sélection du preset natif Google Gemini (Neon, Carbon, 2.5 Pro/Flash)
      await page.getByTestId("provider-wizard-open").click();
      const wizardModal = page.getByTestId("provider-wizard-modal");
      await expect(wizardModal).toBeVisible({ timeout: 15_000 });
      await page.getByTestId("provider-preset-gemini").click();
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });
      await expect(page.getByTestId("provider-wizard-endpoint")).toHaveValue(
        "https://generativelanguage.googleapis.com",
      );

      // Ouvre les options avancées et vérifie le garde-fou anti-fuite de secret dans les en-têtes
      await wizardModal
        .locator("summary", { hasText: /Options avancées/i })
        .first()
        .click();
      const headersArea = wizardModal.getByLabel("En-têtes HTTP personnalisés (non secrets)");
      await expect(headersArea).toBeVisible({ timeout: 10_000 });
      await headersArea.fill("x-goog-api-key: forbidden-inline-secret");
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-3")).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-wizard-save").click();
      await expect(wizardModal).toContainText(
        /En-tête refusé.*les secrets doivent rester dans le coffre sécurisé/i,
        { timeout: 10_000 },
      );
      await humanPause(page, 1200);
      await demo.captureStep(
        1,
        "adr28-gemini-secret-header-blocked",
        "ADR-28 Google Gemini : blocage fail-closed de x-goog-api-key hors coffre sécurisé",
      );

      // 2. Retour Étape 2 -> Étape 1 -> preset Auto-hébergé privé vLLM (CA privée PEM + TLS mutuel)
      await page.getByRole("button", { name: /^Retour$/i }).click();
      await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });
      const headersAreaBack = wizardModal.getByLabel("En-têtes HTTP personnalisés (non secrets)");
      if (await headersAreaBack.isVisible().catch(() => false)) {
        await headersAreaBack.fill("");
      }
      await page.getByRole("button", { name: /^Retour$/i }).click();
      await expect(page.getByTestId("provider-wizard-step-1")).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-preset-vllm").click();
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });
      await expect(page.getByTestId("provider-wizard-endpoint")).toHaveValue(
        "https://vllm.internal/v1",
      );
      const advSummary = wizardModal.locator("summary", { hasText: /Options avancées/i }).first();
      const isAdvOpen = await advSummary.evaluate(
        (el) => el.closest("details")?.hasAttribute("open") ?? false,
      );
      if (!isAdvOpen) await advSummary.click();
      await expect(wizardModal.getByLabel("Certificat d’autorité privée (PEM)")).toBeVisible();
      await expect(wizardModal.getByLabel("Certificat client (TLS mutuel)")).toBeVisible();
      await humanPause(page, 1200);
      await demo.captureStep(
        2,
        "adr28-vllm-selfhosted-mtls",
        "ADR-28 Auto-hébergé vLLM : placement privé, CA PEM et TLS mutuel client",
      );

      // Ferme le wizard proprement
      await page.keyboard.press("Escape");
      await expect(wizardModal).toBeHidden({ timeout: 10_000 });

      // 3. Sécurité & Garde -> Coffre de secrets Zero-Secret Web
      await page.getByRole("tab", { name: "Sécurité & Garde" }).click();
      await page.getByRole("button", { name: "Coffre de secrets" }).click();
      const vaultSection = page.getByRole("region", { name: "Import natif de secrets OS" });
      await expect(vaultSection).toBeVisible({ timeout: 15_000 });
      await expect(vaultSection).toContainText(/isolés côté hôte|fenêtre sécurisée/i);
      await humanPause(page, 1100);
      await demo.captureStep(
        3,
        "vault-zero-secret-references",
        "Coffre de secrets : références non secrètes uniquement (INV-052)",
      );

      // 4. Budgets & Capacité (5/50) : modification réelle 5 -> 8 -> F5 -> retour 5
      await page.getByRole("tab", { name: "Budgets & Capacité" }).click();
      const capSection = page.getByRole("region", { name: "Capacité des exécutions" });
      await expect(capSection).toBeVisible({ timeout: 15_000 });
      const capInput = capSection.getByLabel("Nouveau maximum (1 à 50)");
      await expect(capInput).toBeVisible({ timeout: 10_000 });
      const probeBefore = await demo.probeBackend("before-capacity-update", {
        notes: "Sonde SQLite avant mise à jour capacité d'admission 5 -> 8",
      });
      await capInput.fill("8");
      await capSection.getByRole("button", { name: "Enregistrer la capacité" }).click();
      await expect(capSection).toContainText(/Limite configurée\s*:\s*8 places sur 50/i, {
        timeout: 15_000,
      });
      await humanPause(page, 1100);
      await demo.captureStep(
        4,
        "capacity-8-of-50-saved",
        "Budgets & Capacité : limite d'admission portée à 8/50 + graphiques live",
      );

      // Persistance après F5
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Budgets & Capacité" }).click();
      const capAfterReload = page.getByRole("region", { name: "Capacité des exécutions" });
      await expect(capAfterReload).toContainText(/Limite configurée\s*:\s*8 places sur 50/i, {
        timeout: 15_000,
      });
      const probeAfter = await demo.probeBackend("after-capacity-update-f5", {
        notes: "Persistance SQLite confirmée après F5 sur SetSettings (max_active_executions=8)",
      });
      expect(Number(probeAfter?.sqlite_tables.events_total ?? 0)).toBeGreaterThan(
        Number(probeBefore?.sqlite_tables.events_total ?? 0),
      );

      // Restaure la valeur par défaut 5/50 (invariant INV-016 par défaut)
      await capAfterReload.getByLabel("Nouveau maximum (1 à 50)").fill("5");
      await capAfterReload.getByRole("button", { name: "Enregistrer la capacité" }).click();
      await expect(capAfterReload).toContainText(/Limite configurée\s*:\s*5 places sur 50/i, {
        timeout: 15_000,
      });

      // 5. Accès distant & Guide d'appairage (étape 2 du RemoteAccessWizard)
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      const remoteWizard = page.getByTestId("remote-access-wizard");
      await expect(remoteWizard).toBeVisible({ timeout: 15_000 });
      await remoteWizard.getByRole("button", { name: /Guide d’appairage/i }).click();
      await humanPause(page, 1100);
      await demo.captureStep(
        5,
        "remote-access-pairing-guide",
        "RemoteAccessWizard — Guide d'appairage et accès Web distant sécurisé",
      );

      await demo.probeBackend("final-clean-state", {
        assertZeroBlockedWorkers: true,
        notes: "Zéro worker bloqué et zéro réservation non terminale en fin de démo 16",
      });

      await demo.finalize(context, {
        title: "16 — Extensions ADR-28 (Gemini / Self-Hosted), Coffre Secrets & Budgets 5/50",
        promise:
          "Couverture étendue ADR-28 (Google Gemini natif + garde-fou anti-en-tête secret, auto-hébergé vLLM CA PEM / mTLS), isolation coffre Zero-Secret Web, pilotage persistant de la capacité globale 5/50 avec F5 et guide d'appairage distant.",
        deploymentMode: "Local natif (unleashd + unleash-web)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [],
        specFile: "16-extensions-adr28-providers-connecteurs-et-studio.spec.ts",
      });
    } finally {
      await context.close();
    }
  });
});
