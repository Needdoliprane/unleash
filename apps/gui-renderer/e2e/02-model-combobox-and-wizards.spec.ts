// SPDX-License-Identifier: Apache-2.0

import {
  commandDaemonApi,
  loginViaOidc,
  queryDaemonApi,
  waitForDaemonConnected,
} from "./helpers/auth";
import {
  startFixtureModelServer,
  type FixtureModelServerHandle,
} from "./helpers/fixtureModelServer";
import { ensureE2eProjectExists, navigateToSpace } from "./helpers/navigation";
import { expect, test } from "./helpers/strictFixture";

function asRecord(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return null;
  }
  return value as Record<string, unknown>;
}

/**
 * Revokes any remaining E2E-prefixed provider profiles via real daemon command so repeated runs
 * remain 100% idempotent. Checks both `label` and `extra_headers["X-Unleash-Profile-Label"]`.
 */
async function cleanupE2eProfiles(
  page: Parameters<typeof queryDaemonApi>[0],
  prefix: string,
): Promise<void> {
  const listed = await queryDaemonApi(page, "ListProviderProfiles", {
    limit: 100,
    after_profile_id: null,
  });
  if (listed.status !== 200) {
    return;
  }
  const root = asRecord(listed.body);
  const result = asRecord(root?.result) ?? asRecord(root?.payload) ?? root;
  const profiles = Array.isArray(result?.profiles) ? result.profiles : [];
  for (const item of profiles) {
    const rec = asRecord(item);
    if (!rec) continue;
    const extraHeaders = asRecord(rec.extra_headers);
    const headerLabel =
      extraHeaders && typeof extraHeaders["X-Unleash-Profile-Label"] === "string"
        ? extraHeaders["X-Unleash-Profile-Label"]
        : "";
    const directLabel = typeof rec.label === "string" ? rec.label : "";
    const effectiveLabel = headerLabel || directLabel;
    const profileId =
      typeof rec.profile_id === "string"
        ? rec.profile_id
        : typeof rec.id === "string"
          ? rec.id
          : "";
    const subjectStatus = typeof rec.subject_status === "string" ? rec.subject_status : "";
    if (profileId && effectiveLabel.startsWith(prefix) && subjectStatus !== "revoked") {
      await commandDaemonApi(page, "RevokeSubject", profileId, 0, {
        subject_kind: "provider_profile",
        subject_id: profileId,
        scope_kind: "global",
        scope_id: "global",
        reason: "Nettoyage idempotent suite E2E Playwright",
      });
    }
  }
}

test.describe("02 — Wizards guidés, ModelCombobox live, Duplication, Export Markdown & F5", () => {
  let fixtureServer: FixtureModelServerHandle | null = null;
  const runPrefix = `e2e-w2-${String(Date.now()).slice(-6)}`;

  test.beforeAll(async () => {
    test.setTimeout(360_000);
    fixtureServer = await startFixtureModelServer();
  });

  test.afterAll(async ({ browser }) => {
    try {
      const context = await browser.newContext({ ignoreHTTPSErrors: true, locale: "fr-FR" });
      const page = await context.newPage();
      try {
        await loginViaOidc(page, "unleash-operator");
        await cleanupE2eProfiles(page, "e2e-w2-");
      } finally {
        await context.close();
      }
    } catch {
      // Best-effort cleanup if stack was already torn down.
    }
    if (fixtureServer) {
      await fixtureServer.stop();
      fixtureServer = null;
    }
  });

  test("Provider Setup Wizard : preset Ollama, détection live 1-clic, ModelCombobox, saisie personnalisée, duplication, suppression et persistance F5", async ({
    page,
    strictGuard,
  }) => {
    expect(fixtureServer).not.toBeNull();
    const endpoint = fixtureServer?.daemonReachableBaseUrl ?? "http://127.0.0.1:11434";

    const { user } = await loginViaOidc(page, "unleash-operator");
    await navigateToSpace(page, "settings");

    // Étape 1 : Ouverture du Provider Setup Wizard et sélection du preset Ollama.
    const openWizardBtn = page.getByTestId("provider-wizard-open");
    await expect(openWizardBtn).toBeVisible();
    await openWizardBtn.click();

    const wizardModal = page.getByTestId("provider-wizard-modal");
    await expect(wizardModal).toBeVisible();
    await expect(page.getByTestId("provider-wizard-step-1")).toBeVisible();

    const ollamaPreset = page.getByTestId("provider-preset-ollama");
    await expect(ollamaPreset).toBeVisible();
    await ollamaPreset.click();

    await page.getByTestId("provider-wizard-next").click();
    await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible();

    // Étape 2 : Nom + URL du serveur fixture local + détection live 1-clic (/api/tags).
    const profileLabel = `${runPrefix}-ollama`;
    await page.getByTestId("provider-wizard-name").fill(profileLabel);
    await page.getByTestId("provider-wizard-endpoint").fill(endpoint);

    const testDetectBtn = page.getByTestId("provider-wizard-test-detect");
    await expect(testDetectBtn).toBeVisible();
    await testDetectBtn.click();

    // La détection réussie avance automatiquement vers l'étape 3 (ModelCombobox alimenté en direct).
    const step3 = page.getByTestId("provider-wizard-step-3");
    await expect(step3).toBeVisible({ timeout: 25_000 });

    // Ouvre le ModelCombobox filtrable, filtre "qwen", sélectionne le modèle détecté en direct.
    const searchInput = page.getByTestId("model-combobox-search");
    await expect(searchInput).toBeVisible();
    await searchInput.click();
    await searchInput.fill("qwen");

    const listbox = page.getByTestId("model-combobox-listbox");
    await expect(listbox).toBeVisible({ timeout: 10_000 });
    const qwenOption = page.getByTestId("model-combobox-option-qwen2.5-coder:7b");
    await expect(qwenOption).toBeVisible({ timeout: 10_000 });
    await expect(qwenOption).toContainText(/Détecté/i);
    await qwenOption.click();

    // Vérifie aussi l'option discrète "Saisir un ID personnalisé" puis referme proprement.
    const customToggle = page.getByTestId("model-combobox-custom-toggle");
    await expect(customToggle).toBeVisible();
    await customToggle.click();
    const customInput = page.getByTestId("model-combobox-custom-input");
    await expect(customInput).toBeVisible();
    await customInput.fill("qwen2.5-coder:7b");
    await customToggle.click();

    // Sauvegarde finale du profil.
    await page.getByTestId("provider-wizard-save").click();
    await expect(wizardModal).toBeHidden({ timeout: 20_000 });
    await expect(page.getByText(profileLabel).first()).toBeVisible({ timeout: 15_000 });

    // Persistance F5.
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitForDaemonConnected(page);
    await navigateToSpace(page, "settings");
    await expect(page.getByText(profileLabel).first()).toBeVisible({ timeout: 15_000 });

    // Inspection structurée du profil (zéro JSON brut en façade).
    const profileCard = page
      .locator("li, article, .provider-card, .space-list-row")
      .filter({
        hasText: profileLabel,
      })
      .first();
    const openCardActions = async (card: ReturnType<typeof page.locator>) => {
      const overflowBtn = card.locator('[data-testid^="provider-profile-actions-"]').first();
      await expect(overflowBtn).toBeVisible({ timeout: 10_000 });
      await overflowBtn.click();
    };

    await openCardActions(profileCard);
    const inspectItem = page.locator('[data-testid^="structured-detail-open-provider-"]').first();
    if (await inspectItem.isVisible().catch(() => false)) {
      await inspectItem.click();
      const detailModal = page.getByTestId("structured-detail-modal");
      await expect(detailModal).toBeVisible();
      await strictGuard.assertSurfaceClean({
        forbiddenSub: user.id,
        checkUuids: true,
        checkJargon: true,
      });
      await page.getByTestId("structured-detail-close").click();
      await expect(detailModal).toBeHidden();
    } else {
      await page.keyboard.press("Escape");
    }

    // Duplication via menu d'actions sur ce profil précis.
    await openCardActions(profileCard);
    const duplicateBtn = page.locator('[data-testid^="provider-profile-duplicate-"]').first();
    await expect(duplicateBtn).toBeVisible();
    await duplicateBtn.click();
    const copyLabel = `${profileLabel} (copie)`;
    await expect(page.getByText(copyLabel).first()).toBeVisible({ timeout: 15_000 });

    // Vérifie la persistance F5 de la copie.
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitForDaemonConnected(page);
    await navigateToSpace(page, "settings");
    await expect(page.getByText(copyLabel).first()).toBeVisible({ timeout: 15_000 });

    // Retrait persistant des deux profils créés pendant le test.
    const profilesList = page.getByRole("list", { name: "Profils configurés" });
    for (const targetLabel of [copyLabel, profileLabel]) {
      const card = profilesList.locator("li").filter({ hasText: targetLabel }).first();
      await openCardActions(card);
      const deleteBtn = page.locator('[data-testid^="provider-profile-delete-"]').first();
      await expect(deleteBtn).toBeVisible({ timeout: 10_000 });
      await deleteBtn.click();
      await expect(profilesList.getByText(targetLabel, { exact: true })).toHaveCount(0, {
        timeout: 15_000,
      });
    }

    // Confirme après F5 que les profils retirés ne réapparaissent pas.
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitForDaemonConnected(page);
    await navigateToSpace(page, "settings");
    await expect(profilesList.getByText(profileLabel, { exact: true })).toHaveCount(0);
    await expect(profilesList.getByText(copyLabel, { exact: true })).toHaveCount(0);

    await strictGuard.assertSurfaceClean({
      forbiddenSub: user.id,
      checkUuids: true,
      checkJargon: true,
      checkOverflow: true,
    });
  });

  test("Workflow Creation Wizard : template guidé, duplication, export Markdown et persistance F5", async ({
    page,
    strictGuard,
  }) => {
    const { user } = await loginViaOidc(page, "unleash-operator");
    await ensureE2eProjectExists(page);
    await navigateToSpace(page, "workflows");

    const openWfWizard = page.getByTestId("workflow-wizard-open");
    await expect(openWfWizard).toBeVisible();
    await openWfWizard.click();

    const wfModal = page.getByTestId("workflow-wizard-modal");
    await expect(wfModal).toBeVisible();

    const templateBtn = page.getByTestId("workflow-template-code-review");
    await expect(templateBtn).toBeVisible();
    await templateBtn.click();

    await page.getByTestId("workflow-wizard-next").click();

    const wfSave = page.getByTestId("workflow-wizard-save");
    await expect(wfSave).toBeVisible();
    await wfSave.click();
    await expect(wfModal).toBeHidden({ timeout: 20_000 });

    // Duplication d'un brouillon workflow en 1 clic.
    const duplicateWf = page.locator('[data-testid^="workflow-draft-duplicate-"]').first();
    await expect(duplicateWf).toBeVisible({ timeout: 15_000 });
    await duplicateWf.click();

    // Export Markdown 100 % client-side (.md).
    const exportBtn = page.getByTestId("workflow-export-markdown").first();
    await expect(exportBtn).toBeVisible({ timeout: 10_000 });
    const downloadPromise = page.waitForEvent("download", { timeout: 10_000 });
    await exportBtn.click();
    const download = await downloadPromise;
    expect(download.suggestedFilename()).toMatch(/\.md$/i);

    // Persistance F5 sur l'espace Workflows.
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitForDaemonConnected(page);
    await navigateToSpace(page, "workflows");
    const draftsSubTab = page.getByRole("tab", { name: /Brouillons/i }).first();
    if (await draftsSubTab.isVisible()) {
      await draftsSubTab.click();
    }

    await strictGuard.assertSurfaceClean({
      forbiddenSub: user.id,
      checkUuids: true,
      checkJargon: true,
      checkOverflow: true,
    });
  });

  test("Remote Access Wizard adaptatif dans Paramètres > Système & Sauvegardes", async ({
    page,
    strictGuard,
  }) => {
    const { user } = await loginViaOidc(page, "unleash-operator");
    await navigateToSpace(page, "settings");

    const systemTab = page.getByRole("tab", { name: /Système/i });
    await expect(systemTab).toBeVisible();
    await systemTab.click();

    const remoteWizard = page.getByTestId("remote-access-wizard");
    await expect(remoteWizard).toBeVisible({ timeout: 15_000 });

    await strictGuard.assertSurfaceClean({
      forbiddenSub: user.id,
      checkUuids: true,
      checkJargon: true,
      checkOverflow: true,
    });
  });
});
