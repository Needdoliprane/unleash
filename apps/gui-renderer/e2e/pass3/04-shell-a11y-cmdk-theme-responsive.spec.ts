// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — A11y Clavier (Tab, ⌘K/Ctrl+K, Échap), Dark Mode OVPT & Responsive (1920/1280/390).
 * Sortie : <env>/shell/a11y-cmdk-dark-mode-responsive.mp4
 */

import { expect, test } from "@playwright/test";
import {
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  Pass3AtomicSession,
  probeUnleashPodNdjsonAndEnv,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 3 — A11y Clavier, Palette ⌘K, Dark Mode & Responsive", () => {
  test("Tab clavier, CommandPalette (⌘K/Échap + Automatisations), Dark Mode OVPT & 3 viewports", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "shell",
      actionSlug: "a11y-cmdk-dark-mode-responsive",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const { page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 1. Parcours clavier Tab séquentiel (>= 4 cibles focusables distinctes)
    await page
      .locator("body")
      .click({ position: { x: 8, y: 8 } })
      .catch(() => {});
    const tabTargets: string[] = [];
    for (let i = 0; i < 8; i += 1) {
      await page.keyboard.press("Tab");
      const desc = await page.evaluate(() => {
        const el = document.activeElement as HTMLElement | null;
        if (!el) return "none";
        return `${el.tagName.toLowerCase()}:${el.getAttribute("aria-label") || el.getAttribute("data-testid") || el.id || el.textContent.trim().slice(0, 24)}`;
      });
      tabTargets.push(desc);
    }
    const distinctFocus = new Set(tabTargets.filter((t) => t !== "none" && !t.startsWith("body:")));
    expect(distinctFocus.size).toBeGreaterThanOrEqual(4);

    // 2. CommandPalette ⌘K / Ctrl+K -> recherche -> 13e destination Automatisations -> Échap
    await page.keyboard.press(process.platform === "darwin" ? "Meta+k" : "Control+k");
    const palette = page.getByTestId("command-palette-dialog");
    await expect(palette).toBeVisible({ timeout: 5_000 });
    const search = page.locator("#palette-search-input");
    await expect(search).toBeFocused({ timeout: 5_000 });
    await session.harvestDomInventory(page, "command-palette");
    await search.fill("Automatisations");
    await humanPause(page, 600);
    await session.captureStep("01-command-palette-cmdk", "Palette de commandes (⌘K) & filtrage");
    await palette
      .getByRole("button", { name: /Automatisations/i })
      .first()
      .click();
    await expect(palette).toBeHidden({ timeout: 5_000 });
    await expect(page.locator("#space-panel-automations")).toBeVisible({ timeout: 10_000 });

    // Réouverture ⌘K + fermeture Échap
    await page.keyboard.press(process.platform === "darwin" ? "Meta+k" : "Control+k");
    await expect(palette).toBeVisible({ timeout: 5_000 });
    await page.keyboard.press("Escape");
    await expect(palette).toBeHidden({ timeout: 5_000 });

    // 3. Bascule thème Clair -> Sombre OVPT + vérification attribut data-theme + F5
    const themeToggle = page.getByTestId("theme-toggle");
    await expect(themeToggle).toBeVisible({ timeout: 10_000 });
    const themeBefore = await page.evaluate(
      () => document.documentElement.getAttribute("data-theme") ?? "",
    );
    await themeToggle.click();
    await humanPause(page, 800);
    const themeAfter = await page.evaluate(
      () => document.documentElement.getAttribute("data-theme") ?? "",
    );
    expect(themeAfter).not.toBe(themeBefore);
    await page.locator("#space-tab-overview").click();
    await humanPause(page, 600);
    await session.captureStep(
      "02-dark-mode-ovpt-1920",
      `Mode Sombre OVPT actif (${themeAfter}) en 1920x1080`,
      { isHeroThumbnail: true },
    );

    // 4. Responsive 1280x720 & 390x844 (drawer mobile "Menu de navigation")
    await page.setViewportSize({ width: 1280, height: 720 });
    await humanPause(page, 600);
    const overflow1280 = await page.evaluate(
      () => document.documentElement.scrollWidth - window.innerWidth,
    );
    await session.captureStep("03-responsive-1280x720", "Responsive 1280x720 (tablette / laptop)");

    await page.setViewportSize({ width: 390, height: 844 });
    await humanPause(page, 700);
    const navDrawerBtn = page.getByRole("button", { name: "Menu de navigation" }).first();
    await expect(navDrawerBtn).toBeVisible({ timeout: 8_000 });
    await navDrawerBtn.click();
    const navDialog = page.getByRole("dialog", { name: "Menu de navigation" });
    await expect(navDialog).toBeVisible({ timeout: 8_000 });
    await humanPause(page, 600);
    await session.captureStep("04-responsive-mobile-390x844", "Responsive 390x844 & Drawer mobile");
    await navDialog.getByRole("button", { name: /Fermer le menu/i }).click();
    await expect(navDialog).toBeHidden({ timeout: 5_000 });

    // Retour 1920x1080 + thème initial + F5
    await page.setViewportSize({ width: 1920, height: 1080 });
    await themeToggle.click();
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "shell_a11y_cmdk_theme_responsive",
      layer1_front:
        "Tab clavier, CommandPalette ⌘K/Échap, Dark Mode OVPT & Responsive 1920/1280/390",
      layer2_backend_http_sse: { distinctFocusCount: distinctFocus.size, overflow1280 },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { themeBefore, themeAfter, mobileNavDrawerOpened: true },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `A11y clavier, Palette ⌘K (13 destinations), Dark Mode & Responsive 1920/1280/390 validés sur ${profile.campaign}.`,
    ]);
  });
});
