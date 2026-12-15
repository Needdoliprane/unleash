// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 31 (M58) — Red-Team HTTP Live contre `unleash-web` :
 * Preuve en direct des en-têtes CSP/XFO/nosniff, refus `403` sur `Origin` forgé et CSRF absent,
 * refus `413 Payload Too Large` sans TCP RST, refus `401` anonyme, et continuité opérateur `F5`.
 */

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

test.describe("Démo 31 — Red-Team HTTP Live : CSP, 403 Origin/CSRF, 413 & Continuité", () => {
  test.use({ viewport: { width: 1920, height: 1080 } });

  test("31 — En-têtes CSP/XFO stricts + 403 Origin/CSRF + 413 sans RST + 401 anonyme + UI saine", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "31-redteam-web-live-413-csrf-origin-et-en-tetes-csp");
    const marker = liveMarker("REDTEAM-WEB");

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });

    // Chapitre 1 : Audit live des en-têtes de sécurité et attaques HTTP adversaires
    await demo.announceChapter(1, "Red-Team HTTP Live : CSP, Origin forgé 403, CSRF 403 & 413");
    const rootRes = await fetch(manifest.baseUrl);
    expect(rootRes.status).toBe(200);
    const csp = rootRes.headers.get("content-security-policy") ?? "";
    const xfo = rootRes.headers.get("x-frame-options") ?? "";
    const nosniff = rootRes.headers.get("x-content-type-options") ?? "";
    const referrer = rootRes.headers.get("referrer-policy") ?? "";
    expect(csp).toContain("default-src 'self'");
    expect(xfo).toBe("DENY");
    expect(nosniff).toBe("nosniff");
    expect(referrer).toBe("no-referrer");

    // Attaque 1 : Requête anonyme sans cookie -> 401
    const anonRes = await fetch(`${manifest.baseUrl}/api/v1/query/ListProjects`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        origin: manifest.baseUrl,
      },
      body: JSON.stringify({ project_id: null, payload: {} }),
    });
    expect(anonRes.status, "Unauthenticated query MUST return 401").toBe(401);

    // Récupérer cookie de session du navigateur + CSRF pour prouver 403 Origin forgé & 403 sans CSRF
    const cookies = await context.cookies(manifest.baseUrl);
    const cookieHeader = cookies.map((c) => `${c.name}=${c.value}`).join("; ");
    const statusRes = await fetch(`${manifest.baseUrl}/api/v1/auth/status`, {
      headers: { cookie: cookieHeader },
    });
    const statusJson = (await statusRes.json()) as { csrf_token?: string };
    const csrfToken = statusJson.csrf_token ?? "";
    expect(csrfToken.length).toBeGreaterThan(0);

    // Attaque 2 : Origin forgé -> 403
    const evilOriginRes = await fetch(`${manifest.baseUrl}/api/v1/query/ListProjects`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        cookie: cookieHeader,
        "x-unleash-csrf": csrfToken,
        origin: "https://evil-redteam.example",
      },
      body: JSON.stringify({ project_id: null, payload: {} }),
    });
    expect(evilOriginRes.status, "Forged Origin MUST return 403").toBe(403);

    // Attaque 3 : CSRF manquant -> 403
    const noCsrfRes = await fetch(`${manifest.baseUrl}/api/v1/query/ListProjects`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        cookie: cookieHeader,
        origin: manifest.baseUrl,
      },
      body: JSON.stringify({ project_id: null, payload: {} }),
    });
    expect(noCsrfRes.status, "Missing X-Unleash-CSRF MUST return 403").toBe(403);

    // Attaque 4 : Payload surdimensionné sur /api/v1/auth/login -> 413 sans TCP RST
    const hugeRes = await fetch(`${manifest.baseUrl}/api/v1/auth/login`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        origin: manifest.baseUrl,
      },
      body: "A".repeat(64 * 1024),
    });
    expect(hugeRes.status, "Oversized auth payload MUST return clean HTTP 413").toBe(413);

    // Chapitre 2 : Vérification continuité UI & Panneau Sécurité / Santé après rafale Red-Team
    await demo.announceChapter(2, "Continuité immédiate après rafale Red-Team — Santé & Sécurité");
    const healthBtn = page.getByRole("button", { name: /Santé/i }).first();
    if (await healthBtn.isVisible({ timeout: 3000 }).catch(() => false)) {
      await healthBtn.click();
      await humanPause(page, 1800);
    }
    await demo.captureStep(
      1,
      "redteam-passed-health-panel",
      "Après rafale Red-Team (401/403/413/CSP) — Service 100 % sain et réactif",
      { isThumbnail: true },
    );
    await page.keyboard.press("Escape").catch(() => {});

    await demo.goToSpace("settings");
    const secTab = page.getByRole("tab", { name: /Sécurité|Garde/i }).first();
    if (await secTab.isVisible({ timeout: 3000 }).catch(() => false)) {
      await secTab.click();
      await humanPause(page, 1800);
    }
    await demo.captureStep(
      2,
      "settings-security-guard-healthy",
      "Paramètres Sécurité & Garde — Politique active et session opérateur intacte",
    );

    // F5 complet
    await page.reload({ waitUntil: "domcontentloaded" });
    await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 20_000 });
    await humanPause(page, 1800);
    await demo.probeBackend("post-redteam-web", { assertZeroBlockedWorkers: true });

    demo.recordCustomProbe(
      "live-http-redteam-matrix",
      {
        csp_strict: csp.includes("default-src 'self'"),
        x_frame_options: xfo,
        nosniff,
        referrer_policy: referrer,
        anon_query_status: anonRes.status,
        forged_origin_status: evilOriginRes.status,
        missing_csrf_status: noCsrfRes.status,
        oversized_payload_status: hugeRes.status,
      },
      anonRes.status === 401 &&
        evilOriginRes.status === 403 &&
        noCsrfRes.status === 403 &&
        hugeRes.status === 413,
      "Matrice Red-Team live 100 % PASS : CSP/XFO/nosniff + 401 + 403 Origin + 403 CSRF + 413 sans RST",
    );

    await demo.finalize(context, {
      title: "31 — Red-Team HTTP Live : CSP, 403 Origin/CSRF, 413 & Continuité",
      promise:
        "Vérification en boîte noire sur le vrai unleash-web : CSP strict, XFO DENY, 401 anonyme, 403 Origin forgé & CSRF absent, 413 propre sans TCP RST et continuité opérateur F5.",
      deploymentMode: "Local réel (unleashd + unleash-web durci ADR-27)",
      authProfile: manifest.authMode,
      modelsUsed: [],
      specFile: "31-redteam-web-live-413-csrf-origin-et-en-tetes-csp.spec.ts",
      liveRunMarker: marker,
      zeroCheatProof:
        "Vraies requêtes HTTP adversaires exécutées contre unleash-web actif (401/403/403/413).",
    });
  });
});
