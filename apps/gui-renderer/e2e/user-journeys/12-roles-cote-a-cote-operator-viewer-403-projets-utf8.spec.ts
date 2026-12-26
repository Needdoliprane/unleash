// SPDX-License-Identifier: Apache-2.0
/**
 * Film 12 — Rôles Côte-à-Côte : `unleash-operator` vs `unleash-viewer` (HTTP `403`, Projets UTF-8,
 * Triple-Clic Idempotent `=1`, Session 2 & Déconnexion, Standard v5.3).
 * Promu de `e2e/pass5/01-auth-rbac-viewer-and-shell.spec.ts` + `e2e/pass5/02-overview-projects-utf8-doubleclick-and-chat.spec.ts`.
 *
 * Preuves 5 couches (`qa-cloud` vidéo 1080p FR+EN / `dev-cloud` probes only) :
 * - `verifyCld059Keycloak(profile)` + `HEAD /` (`200`, `X-Frame-Options: DENY`, CSP, corps vide) + `GET /api/v1/secrets/import-write-only` (`405`).
 * - `unleash-operator` crée un projet UTF-8 avec triple-clic souris réel (`clickCount: 3`) -> strictement `1` appel
 *   `CreateProject` et `1` projet en SQLite (`ListProjects`), persiste après F5 et Session 2 indépendante.
 * - Déconnexion explicite (`remote-logout-button`) -> `remote-auth-gate` + API `ListProjects` `401`.
 * - `unleash-viewer` tenté SUR LA PAGE ENREGISTRÉE après purge cookies -> refus HTTP `403` au callback OIDC,
 *   `0` cookie session émis, API `ListProjects` & `CreateProject` `401`, persistance du blocage après F5.
 * - Logs NDJSON pod (`0` invalide, `0` secret) + VictoriaLogs (`0` secret).
 */

import { expect, test } from "@playwright/test";
import {
  execUnleashOpQuery,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  probeUnleashPodNdjsonAndEnv,
  queryVictoriaLogsWithRetry,
  selectAndVerifyProjectInTopBar,
  UserJourneyStudio,
  verifyCld059Keycloak,
  waitUnleashConnected,
} from "./studio";

test.describe("User Journey 12 — Rôles Côte-à-Côte : Operator UTF-8 Idempotent vs Viewer 403", () => {
  test("Operator UTF-8 triple-clic (=1) + F5 + Session 2 + Logout 401 + Viewer OIDC 403 (0 cookie)", async ({
    browser,
  }) => {
    test.setTimeout(300_000);
    const profile = loadActiveProfile();

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "12-roles-cote-a-cote-operator-viewer-403-projets-utf8",
      profile,
      allowExternalNetwork: profile.profile === "cloud",
      story: {
        category: "qualif+demo",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass5/01-auth-rbac-viewer-and-shell.spec.ts + e2e/pass5/02-overview-projects-utf8-doubleclick-and-chat.spec.ts",
        title_fr: "12 — Rôles Côte-à-Côte : Opérateur UTF-8 Idempotent vs Viewer Bloqué 403",
        title_en: "12 — Side-by-Side Roles: Idempotent UTF-8 Operator vs Blocked 403 Viewer",
        persona_fr: "Claire Moreau (Opératrice) & Marc Lefèvre (Lecteur) — Helvetia Conseil",
        persona_en: "Claire Moreau (Operator) & Marc Lefèvre (Viewer) — Helvetia Conseil",
        promise_fr:
          "Comparer en direct l'expérience opérateur complète (projet UTF-8, triple-clic idempotent, F5, Session 2, déconnexion 401) face au refus RBAC fail-closed HTTP 403 d'un compte viewer.",
        promise_en:
          "Compare the full operator experience (UTF-8 project, idempotent triple-click, F5, Session 2, 401 logout) side by side with a fail-closed HTTP 403 RBAC denial for a viewer account.",
        magic_moments_fr: [
          "Triple-clic souris réel sur Créer le projet UTF-8 : strictement 1 commande envoyée et 1 projet en SQLite",
          "Persistance du projet UTF-8 confirmée après F5 et sur une Session 2 opérateur indépendante",
          "Déconnexion explicite basculant sur remote-auth-gate avec révocation immédiate de l'API (HTTP 401)",
          "Connexion unleash-viewer refusée HTTP 403 au callback OIDC avec 0 cookie session et API bloquée 401",
        ],
        magic_moments_en: [
          "Real mouse triple-click on Create Project (UTF-8): strictly 1 command sent and 1 SQLite row created",
          "UTF-8 project persistence confirmed across F5 reload and an independent operator Session 2",
          "Explicit logout returns to remote-auth-gate with immediate API session revocation (HTTP 401)",
          "unleash-viewer sign-in rejected HTTP 403 at OIDC callback with zero session cookies and 401 API block",
        ],
        limits_tested_fr: [
          "En-têtes sécurité HEAD / (X-Frame-Options: DENY, CSP) et rejet GET /secrets/import-write-only (405)",
          "Idempotence stricte contre les clics rapides répétés sur création de projet UTF-8 multilingue",
          "RBAC fail-closed : 0 cookie __Host-unleash_session émis pour unleash-viewer et blocage maintenu après F5",
        ],
        limits_tested_en: [
          "HEAD / security headers (X-Frame-Options: DENY, CSP) and GET /secrets/import-write-only rejection (405)",
          "Strict idempotency against rapid repeated clicks during multilingual UTF-8 project creation",
          "Fail-closed RBAC: zero __Host-unleash_session cookies issued for unleash-viewer, persisting across F5",
        ],
        connected_products: ["unleash", "keycloak-sso"],
      },
    });

    // Autoriser UNIQUEMENT les statuts négatifs attendus sur nos tests de sécurité RBAC / logout / 405
    studio.allowHttpError(/\/api\/v1\/auth\/oidc\/callback/, 403);
    studio.allowHttpError(/\/api\/v1\/query\/ListProjects/, 401);
    studio.allowHttpError(/\/api\/v1\/command\/CreateProject/, 401);
    studio.allowHttpError(/\/api\/v1\/secrets\/import-write-only/, 405);
    studio.allowConsolePattern(/Failed to load resource|403|401|405/i);

    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const viewer = loadHandoffUser(profile, "unleash", "unleash-viewer");

    const cld059 = verifyCld059Keycloak(profile);
    expect(cld059).toBeTruthy();

    const { context, page } = await studio.openBrowserContext(browser);

    // 1. Contrôles de durcissement HTTP : HEAD / (200 + DENY + CSP + corps vide) & GET import-write-only (405)
    const headRes = await context.request.head(`${profile.unleashUrl}/`);
    expect(headRes.status()).toBe(200);
    expect(headRes.headers()["x-frame-options"]).toBe("DENY");
    expect(headRes.headers()["content-security-policy"]).toBeTruthy();
    expect((await headRes.body()).length).toBe(0);

    const secGet = await context.request.get(
      `${profile.unleashUrl}/api/v1/secrets/import-write-only`,
    );
    expect(secGet.status()).toBe(405);

    // 2. Connexion OIDC unleash-operator sur la page enregistrée
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    const authStatus = await page.evaluate(async () => {
      const r = await fetch("/api/v1/auth/status", { credentials: "same-origin" });
      return { status: r.status, body: (await r.json()) as Record<string, unknown> };
    });
    expect(authStatus.status).toBe(200);
    expect(authStatus.body.authenticated).toBe(true);

    await studio.narrate(
      page,
      "Connexion Opérateur OIDC (Keycloak PKCE S256)",
      "Operator OIDC Sign-In (Keycloak PKCE S256)",
      "Claire s'authentifie en tant qu'unleash-operator : en-têtes CSP/DENY et session active vérifiés.",
      "Claire signs in as unleash-operator: CSP/DENY headers and active OIDC session are verified.",
      2_600,
    );

    // 3. Création projet UTF-8 multilingue avec triple-clic souris réel -> strictement 1 projet créé !
    const projectName = `e2e-${studio.runId}-Opérateur 🚀 Étage2 — 日本語`;
    const topCreateBtn = page.getByRole("button", { name: /^Nouveau projet$/i }).first();
    await expect(topCreateBtn).toBeVisible();
    await topCreateBtn.click();

    const nameInput = page.getByLabel(/Nom du projet/i).first();
    await expect(nameInput).toBeVisible();
    await studio.typeHuman(page, nameInput, projectName);

    const submitCreateBtn = page.getByRole("button", { name: /^Créer le projet$/i }).first();
    await expect(submitCreateBtn).toBeEnabled();
    let createProjectCalls = 0;
    page.on("request", (req) => {
      if (req.url().includes("/api/v1/command/CreateProject")) {
        createProjectCalls += 1;
      }
    });
    const createRespPromise = page.waitForResponse(
      (res) => res.url().includes("/api/v1/command/CreateProject"),
      { timeout: 20_000 },
    );
    await submitCreateBtn.scrollIntoViewIfNeeded();
    const box = await submitCreateBtn.boundingBox();
    if (!box) throw new Error("Bouton Créer le projet sans boundingBox");
    await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2, { clickCount: 3 });
    const createResp = await createRespPromise;
    expect(createResp.status()).toBe(200);
    await page.waitForTimeout(400);
    expect(createProjectCalls).toBe(1);

    // Vérification Couche 3 SQLite côté unleashd : exactement 1 projet avec ce nom UTF-8
    const projectsSql = execUnleashOpQuery(profile, "ListProjects", []) as {
      result?:
        | Array<{ project_id: string; name: string }>
        | {
            items?: Array<{ project_id: string; name: string }>;
            projects?: Array<{ project_id: string; name: string }>;
          };
      items?: Array<{ project_id: string; name: string }>;
      projects?: Array<{ project_id: string; name: string }>;
    };
    const projectRows = Array.isArray(projectsSql.result)
      ? projectsSql.result
      : (projectsSql.result?.items ??
        projectsSql.result?.projects ??
        projectsSql.items ??
        projectsSql.projects ??
        []);
    const matching = projectRows.filter((p) => p.name === projectName);
    expect(matching.length).toBe(1);
    const createdProjectId = matching[0]?.project_id ?? "";
    expect(createdProjectId.length).toBeGreaterThan(0);

    await selectAndVerifyProjectInTopBar(page, projectName);

    await studio.narrate(
      page,
      "Projet UTF-8 & Triple-Clic Idempotent (= 1)",
      "UTF-8 Project & Idempotent Triple-Click (= 1)",
      "Malgré un triple-clic rapide sur un titre UTF-8, une seule commande et un seul projet existent.",
      "Despite a rapid triple-click on a UTF-8 title, strictly one command and one SQLite project exist.",
      2_800,
    );

    // 4. Persistance F5 + contrôle Chat (export vide désactivé) + Session 2 opérateur indépendante
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, projectName);

    await navigateSpace(page, /^Chat$/i);
    await expect(page.getByTestId("chat-export-markdown")).toBeDisabled();
    await navigateSpace(page, /^Vue d[’']ensemble$/i);

    const ctxOp2 = await browser.newContext({
      viewport: { width: 1440, height: 900 },
      ignoreHTTPSErrors: true,
    });
    const pageOp2 = await ctxOp2.newPage();
    await loginViaKeycloak(pageOp2, profile.unleashUrl, operator);
    await waitUnleashConnected(pageOp2);
    await selectAndVerifyProjectInTopBar(pageOp2, projectName);
    await ctxOp2.close();

    await studio.narrate(
      page,
      "Persistance F5 & Session 2 Opérateur Validées",
      "F5 Persistence & Independent Operator Session 2",
      "Le projet UTF-8 survit à F5 et s'affiche à l'identique dans une seconde session navigateur.",
      "The UTF-8 project persists across F5 and appears identically in an independent browser session.",
      2_600,
    );

    // 5. Déconnexion explicite Opérateur -> remote-auth-gate + API 401
    const logoutBtn = page.getByTestId("remote-logout-button");
    await expect(logoutBtn).toBeVisible();
    await logoutBtn.click();
    await expect(page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 20_000 });

    const postLogoutCheck = await context.request.post(
      `${profile.unleashUrl}/api/v1/query/ListProjects`,
      {
        headers: { origin: profile.unleashUrl },
        data: { project_id: null, payload: {} },
      },
    );
    expect(postLogoutCheck.status()).toBe(401);

    await studio.narrate(
      page,
      "Déconnexion Propre : Portail Fermé & API 401",
      "Clean Logout: Auth Gate & API 401 Revocation",
      "Après déconnexion, l'écran revient sur remote-auth-gate et toute requête API échoue en HTTP 401.",
      "After logout, the UI locks on remote-auth-gate and any API call fails immediately with HTTP 401.",
      2_600,
    );

    // 6. Rôle unleash-viewer tenté CÔTÉ ENREGISTRÉ (purge cookies SSO puis connexion Marc Lefèvre -> 403)
    await context.clearCookies();
    let viewerCallbackStatus = 0;
    page.on("response", (res) => {
      if (res.url().includes("/api/v1/auth/oidc/callback")) {
        viewerCallbackStatus = res.status();
      }
    });

    await page.goto(profile.unleashUrl, { waitUntil: "domcontentloaded" });
    const ssoBtn = page.getByTestId("remote-auth-oidc-button");
    await expect(ssoBtn).toBeVisible({ timeout: 15_000 });
    await ssoBtn.click();
    await expect(page.locator("#username")).toBeVisible({ timeout: 15_000 });
    await page.locator("#username").fill(viewer.username);
    await page.locator("#password").fill(viewer.password);
    await page.locator("#kc-login").click();
    await page.waitForLoadState("networkidle").catch(() => {});

    expect(viewerCallbackStatus).toBe(403);
    const viewerSessionCookies = (await context.cookies(profile.unleashUrl)).filter(
      (c) =>
        (c.name === "__Host-unleash_session" || c.name === "unleash_session") && c.value.length > 0,
    );
    expect(viewerSessionCookies.length).toBe(0);
    await expect(page.locator(".app-shell")).toHaveCount(0);

    await studio.narrate(
      page,
      "Rôle unleash-viewer Refusé HTTP 403 (0 Cookie)",
      "unleash-viewer Denied HTTP 403 (Zero Cookies)",
      "Marc se connecte en unleash-viewer : le callback OIDC rejette en 403 sans émettre de cookie.",
      "Marc signs in as unleash-viewer: the OIDC callback denies with HTTP 403 and zero session cookies.",
      3_000,
    );

    // Vérifier API 401 lecture & mutation pour le viewer + persistance blocage F5
    const viewerListCheck = await context.request.post(
      `${profile.unleashUrl}/api/v1/query/ListProjects`,
      {
        headers: { origin: profile.unleashUrl },
        data: { project_id: null, payload: {} },
      },
    );
    expect(viewerListCheck.status()).toBe(401);

    const viewerMutCheck = await context.request.post(
      `${profile.unleashUrl}/api/v1/command/CreateProject`,
      {
        headers: { origin: profile.unleashUrl, "content-type": "application/json" },
        data: {
          command_id: "00000000-0000-4000-8000-000000001201",
          aggregate_id: "00000000-0000-4000-8000-000000001202",
          project_id: null,
          expected_revision: 0,
          payload: { name: "e2e-uj12-viewer-must-fail" },
        },
      },
    );
    expect(viewerMutCheck.status()).toBe(401);

    // Retour à la racine Unleash + F5 : reste bloqué sur remote-auth-gate (0 session, 0 .app-shell)
    await page.goto(profile.unleashUrl, { waitUntil: "domcontentloaded" });
    await expect(page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 15_000 });
    await page.reload({ waitUntil: "domcontentloaded" });
    await expect(page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 15_000 });
    await expect(page.locator(".app-shell")).toHaveCount(0);

    // 7. Sondes Couche 3 : Pod NDJSON/env + VictoriaLogs (0 secret)
    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);
    expect(podProbe.forbiddenEnvKeys).toEqual([]);

    const vlogs = queryVictoriaLogsWithRetry(
      profile,
      `cluster_env:="${profile.env}" kubernetes.pod_namespace:="${profile.namespace}" _time:15m`,
      1,
      15,
    );
    expect(vlogs.secretLeaks).toBe(0);

    await studio.narrate(
      page,
      "RBAC Fail-Closed Vérifié après F5 & 0 Secret",
      "Fail-Closed RBAC Confirmed Post-F5 & Zero Secrets",
      "Même après F5, l'accès viewer reste bloqué en 401/403 et VictoriaLogs confirme zéro secret.",
      "Even after F5, viewer access stays locked at 401/403 and VictoriaLogs confirms zero secret leaks.",
      2_600,
    );

    studio.recordProbe({
      action: "roles_cote_a_cote_operator_viewer_403_projets_utf8",
      layer1_front: `Operator UTF-8 triple-click (${projectName}) + F5 + Session 2 + Logout + Viewer 403`,
      layer2_backend_http_sse: {
        headRootStatus: headRes.status(),
        secretImportGetStatus: secGet.status(),
        createProjectCalls,
        postLogoutApiStatus: postLogoutCheck.status(),
        viewerCallbackStatus,
        viewerListApiStatus: viewerListCheck.status(),
        viewerMutationApiStatus: viewerMutCheck.status(),
      },
      layer3_external_persistent: {
        cld059,
        sqliteProjectCount: matching.length,
        createdProjectId,
        viewerSessionCookiesCount: viewerSessionCookies.length,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        vlogsSecretLeaks: vlogs.secretLeaks,
      },
      layer4_ui_return: {
        operatorLogoutGateVisible: true,
        viewerShellCount: 0,
      },
      layer5_persistence_f5_and_2nd_session: {
        operatorF5Ok: true,
        operatorSession2Ok: true,
        viewerStillBlockedPostF5: true,
      },
    });

    await studio.finalize([
      `Film 12 PASS (${profile.campaign}) : Operator UTF-8 triple-clic (=1), F5, Session 2, logout 401, Viewer OIDC 403 (0 cookie, API 401) & 0 secret VictoriaLogs.`,
    ]);
  });
});
