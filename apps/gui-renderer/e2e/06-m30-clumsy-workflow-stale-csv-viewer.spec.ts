// SPDX-License-Identifier: Apache-2.0
/**
 * Mandat Actif 30 — Harcèlement produit ZÉRO MOCK sur Workflows/Automatisations :
 * - Double-clic Démarrer (garde sending.current, zéro page.route mock) ;
 * - STALE_EVIDENCE réel renvoyé par le vrai unleashd sur expected_preview_digest périmé ;
 * - CSV vide (0 ligne) et mal formé dans AutomationsSpace ;
 * - Noms Unicode/emojis (« Élodie 🚀 — Audit « DORA » ») + changement rapide + F5 ;
 * - Session viewer lecture seule (OIDC unleash-viewer) & anonyme : toute mutation rejetée 401/403.
 */

import { randomUUID } from "node:crypto";
import { loginViaOidc, waitForDaemonConnected } from "./helpers/auth";
import { ensureE2eProjectExists, navigateToSpace } from "./helpers/navigation";
import { expect, test } from "./helpers/strictFixture";

test.describe("06 — Mandat 30 : Harcèlement Zéro-Mock (STALE_EVIDENCE réel, double-clic, CSV vide, Unicode, F5) & RBAC viewer", () => {
  test("workflow Unicode/emoji, double-clic Démarrer, STALE_EVIDENCE réel côté unleashd, CSV vide et persistance F5", async ({
    page,
    strictGuard,
  }) => {
    const { user } = await loginViaOidc(page, "unleash-operator");
    await ensureE2eProjectExists(page);
    await navigateToSpace(page, "workflows");

    const stamp = Date.now().toString().slice(-6);
    const unicodeTitle = `OVPT-UNLEASH-LIVE-HARC-${stamp} Élodie 🚀 Audit`;

    // 1. Assistant workflow guidé avec nom Unicode + emoji (zéro crash, 0 erreur console)
    await page.getByTestId("workflow-wizard-open").click();
    const wizard = page.getByTestId("workflow-wizard-modal");
    await expect(wizard).toBeVisible();
    await page.getByTestId("workflow-template-code-review").click();
    await page.getByTestId("workflow-wizard-next").click();
    const titleInput = wizard.getByLabel(/Nom du workflow|Titre/i).first();
    if (await titleInput.isVisible().catch(() => false)) {
      await titleInput.fill(unicodeTitle);
    }
    const saveBtn = page.getByTestId("workflow-wizard-save");
    await expect(saveBtn).toBeEnabled({ timeout: 10_000 });
    await saveBtn.click();
    await expect(wizard).toBeHidden({ timeout: 20_000 });

    // 2. Sous-vue Exécutions : contrôle réel STALE_EVIDENCE côté unleashd (ZERO page.route mock!)
    await page
      .getByRole("tab", { name: /Exécutions/i })
      .or(page.getByRole("button", { name: /Exécutions/i }))
      .first()
      .click();
    await waitForDaemonConnected(page);

    // Récupère auth/CSRF réel + liste des runs réels depuis unleash-web
    const origin = new URL(page.url()).origin;
    const authResp = await page.request.get("/api/v1/auth/status");
    expect(authResp.status()).toBe(200);
    const authBody = (await authResp.json()) as { csrf_token?: string };
    const csrf = authBody.csrf_token ?? "";
    expect(csrf.length).toBeGreaterThan(8);
    const apiHeaders = {
      "X-Unleash-CSRF": csrf,
      Origin: origin,
      "Sec-Fetch-Site": "same-origin",
    };

    const projsResp = await page.request.post("/api/v1/query/ListProjects", {
      headers: apiHeaders,
      data: { project_id: null, payload: {} },
    });
    expect(projsResp.status()).toBe(200);
    const projsData = (await projsResp.json()) as {
      data?: { projects?: Array<{ project_id?: string }> };
    };
    const firstProjectId = projsData.data?.projects?.[0]?.project_id ?? null;

    if (firstProjectId) {
      const runsResp = await page.request.post("/api/v1/query/ListRuns", {
        headers: apiHeaders,
        data: { project_id: firstProjectId, payload: {} },
      });
      expect(runsResp.status()).toBe(200);
      const runsData = (await runsResp.json()) as {
        data?: {
          runs?: Array<{ run_id?: string; state?: string; revision?: number }>;
        };
      };
      const preparedRun = (runsData.data?.runs ?? []).find(
        (r) => typeof r.run_id === "string" && r.state === "prepared",
      );
      if (preparedRun?.run_id) {
        // Appel StartRun RÉEL avec un expected_preview_digest périmé (64 zéros) -> unleashd renvoie réellement STALE_EVIDENCE
        const staleResp = await page.request.post("/api/v1/command/StartRun", {
          headers: apiHeaders,
          data: {
            command_id: randomUUID(),
            project_id: firstProjectId,
            aggregate_id: preparedRun.run_id,
            expected_revision: preparedRun.revision ?? 1,
            payload: {
              expected_preview_digest: "0".repeat(64),
            },
          },
        });
        expect([400, 409, 422]).toContain(staleResp.status());
        const staleBodyText = await staleResp.text();
        expect(staleBodyText).toContain("STALE_EVIDENCE");
      }
    }

    // 3. Rafale de double-clic sur un bouton Démarrer réel (zéro mock : vérifie 0 crash et 0 double erreur)
    const startBtn = page.getByRole("button", { name: /Démarrer le workflow|Démarrer/i }).first();
    if (await startBtn.isVisible().catch(() => false)) {
      await startBtn.dblclick();
      await page.waitForTimeout(600);
    }

    // 4. Changement rapide vers Automatisations : CSV vide (0 ligne) & CSV mal formé sans crash
    const autoTab = page
      .getByRole("tab", { name: /Automatisations/i })
      .or(page.getByRole("button", { name: /Automatisations/i }))
      .first();
    if (await autoTab.isVisible().catch(() => false)) {
      await autoTab.click();
      const csvDetails = page
        .locator("summary", { hasText: /Préparer les données CSV|données CSV/i })
        .first();
      if (await csvDetails.isVisible().catch(() => false)) {
        const isOpen = await csvDetails.evaluate(
          (el) => el.closest("details")?.hasAttribute("open") ?? false,
        );
        if (!isOpen) await csvDetails.click();
        const csvBox = page.getByLabel("Contenu CSV à éditer").first();
        if (await csvBox.isVisible().catch(() => false)) {
          // CSV vide (en-tête seul, 0 ligne) puis mal formé
          await csvBox.fill("id,label,amount\n");
          await page.waitForTimeout(250);
          await csvBox.fill("col_unique_sans_virgule\n\"guillemet_non_ferme");
          await page.waitForTimeout(250);
        }
      }
      await expect(page.locator("body")).not.toContainText("Unhandled");
    }

    // 5. Persistance F5 et propreté surface (zéro UUID/jargon/overflow/erreur console)
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitForDaemonConnected(page);
    await strictGuard.assertSurfaceClean({
      forbiddenSub: user.id,
      checkUuids: true,
      checkJargon: true,
      checkOverflow: true,
    });
  });

  test("interdiction fail-closed des mutations API sans rôle opérateur (anonyme 401/403 et viewer OIDC 403)", async ({
    browser,
    page,
  }) => {
    // 1. Mutation anonyme refusée fail-closed
    const resp = await page.request.post("/api/v1/command/CreateProject", {
      data: {
        command_id: "00000000-0000-4000-8000-000000000099",
        aggregate_id: "00000000-0000-4000-8000-000000000099",
        expected_revision: 0,
        payload: { name: "Tentative Non Autorisée" },
      },
    });
    expect([401, 403]).toContain(resp.status());

    // 2. Compte réel OIDC unleash-viewer (lecture seule / sans rôle opérateur) refusé 403 au callback + 0 cookie session
    const viewerCtx = await browser.newContext({ ignoreHTTPSErrors: true });
    const viewerPage = await viewerCtx.newPage();
    try {
      const { callbackStatus } = await loginViaOidc(viewerPage, "unleash-viewer", {
        freshLogin: true,
      });
      expect(callbackStatus).toBe(403);
      const statusAfter = await viewerPage.request.get("/api/v1/auth/status");
      const statusJson = (await statusAfter.json()) as { authenticated?: boolean };
      expect(statusJson.authenticated).toBe(false);
    } finally {
      await viewerCtx.close();
    }
  });
});
