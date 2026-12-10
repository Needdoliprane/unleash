// SPDX-License-Identifier: Apache-2.0

import { expect, type Page } from "@playwright/test";

export type SpaceTabId =
  | "chat"
  | "overview"
  | "workflows"
  | "conversations"
  | "agents"
  | "knowledge"
  | "activity"
  | "reports"
  | "skills"
  | "connectors"
  | "workspaces"
  | "settings";

export const ALL_TWELVE_SPACES: readonly SpaceTabId[] = [
  "chat",
  "overview",
  "workflows",
  "conversations",
  "agents",
  "knowledge",
  "activity",
  "reports",
  "skills",
  "connectors",
  "workspaces",
  "settings",
];

/**
 * Navigates to one of the 12 primary spaces via the sidebar tab (opening the drawer automatically
 * on narrow viewports and waiting on the target panel since mobile drawers auto-close on selection).
 */
export async function navigateToSpace(page: Page, spaceId: SpaceTabId): Promise<void> {
  const panel = page.locator(`#space-panel-${spaceId}`);
  if (await panel.isVisible().catch(() => false)) {
    return;
  }

  const tab = page.locator(`#space-tab-${spaceId}`);
  for (let attempt = 0; attempt < 3; attempt += 1) {
    if (!(await tab.isVisible().catch(() => false))) {
      const menuButton = page.getByRole("button", { name: "Menu de navigation" });
      await menuButton.waitFor({ state: "visible", timeout: 15_000 });
      await menuButton.click();
    }
    try {
      await tab.waitFor({ state: "visible", timeout: 5_000 });
      await tab.click({ timeout: 5_000 });
      await expect(panel).toBeVisible({ timeout: 15_000 });
      return;
    } catch {
      if (attempt === 2) {
        throw new Error(`Impossible d'ouvrir l'espace #space-tab-${spaceId}`);
      }
    }
  }
}

/**
 * Ensures at least one project exists in the live daemon and is selected in the top bar.
 * Uses a deterministic E2E project name so repeated runs stay idempotent.
 */
export async function ensureE2eProjectExists(
  page: Page,
  projectName = "E2E Qualification Workspace",
): Promise<void> {
  await navigateToSpace(page, "overview");
  const createTrigger = page.getByRole("button", { name: "Nouveau projet" }).first();
  const projectInput = page.getByRole("combobox", { name: "Projet actif" });

  await projectInput.waitFor({ state: "visible", timeout: 15_000 });
  const currentValue = (await projectInput.inputValue()).trim();
  if (currentValue.length > 0) {
    return;
  }

  await createTrigger.click();
  const nameField = page.getByLabel(/Nom du projet/i).first();
  await nameField.waitFor({ state: "visible", timeout: 10_000 });
  await nameField.fill(projectName);

  const submitBtn = page.getByRole("button", { name: /Créer le projet/i }).first();
  await submitBtn.click();

  await expect
    .poll(async () => (await projectInput.inputValue()).trim().length, {
      timeout: 15_000,
    })
    .toBeGreaterThan(0);
}
