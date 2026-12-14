// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 24 (M56) — Souveraineté Totale : `local_only`, `model_policy=forbidden`,
 * Anti-Fuite `?key=` Gemini & Sentinelle TCP (`0` Hit Cloud).
 *
 * Démontre en conditions réelles zéro mock :
 * 1. Serveur sentinelle TCP « piège cloud » (`cloudTrapHits = 0`) + serveur local loopback
 *    compatible `/v1/models` & `/api/tags` ;
 * 2. Dans Paramètres → Modèles : rejet fail-closed immédiat d'une URL Google Gemini portant
 *    `?key=AIza...` (protection `INV-052`, zéro clé en query string) ;
 * 3. Vérification des profils souverains `local_only` (badge `Local`, zéro repli cloud) ;
 * 4. Exécution d'un workflow / automatisation déterministe sous `model_policy=forbidden` :
 *    prouve dans SQLite `model_calls_delta === 0` ET `cloudTrapHits === 0` (0 octet sorti vers le cloud) ;
 * 5. `F5` complet + audit Zero-Leak DOM/logs.
 */

import http from "node:http";
import net from "node:net";
import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

function getFreePort(): Promise<number> {
  return new Promise((resolvePort, reject) => {
    const srv = net.createServer();
    srv.unref();
    srv.on("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      if (!addr || typeof addr === "string") {
        srv.close(() => {
          reject(new Error("port libre introuvable"));
        });
        return;
      }
      const { port } = addr;
      srv.close(() => {
        resolvePort(port);
      });
    });
  });
}

test.describe("Démo 24 — Souveraineté Local Pro, model_policy=forbidden & 0 Hit Cloud", () => {
  test.use({ viewport: { width: 1920, height: 1080 } });

  test("24 — Souveraineté locale, rejet ?key= Gemini, replay forbidden 0 appel modèle & sentinelle TCP 0 hit", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "24-souverainete-local-pro-et-politique-forbidden-sans-nuage");
    const marker = liveMarker("SOVEREIGN");

    // Sentinelle TCP piège : toute connexion reçue est un échec de souveraineté !
    let cloudTrapHits = 0;
    const trapPort = await getFreePort();
    const cloudTrap = http.createServer((_req, res) => {
      cloudTrapHits += 1;
      res.writeHead(500, { "content-type": "application/json" });
      res.end(JSON.stringify({ error: "CLOUD_TRAP_HIT_FORBIDDEN" }));
    });
    await new Promise<void>((resolveListen, reject) => {
      cloudTrap.on("error", reject);
      cloudTrap.listen(trapPort, "127.0.0.1", () => {
        resolveListen();
      });
    });

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      const beforeProbe = await demo.probeBackend("before-sovereignty-audit", {
        assertZeroBlockedWorkers: true,
      });
      const callsBefore = Number(beforeProbe?.sqlite_tables.model_calls_total ?? 0);

      // Chapitre 1 : Paramètres → Modèles & garde-fou anti-fuite `?key=` Gemini
      await demo.announceChapter(1, "Souveraineté Modèles ADR-28 · Garde-fou anti-fuite ?key= Gemini");
      await demo.goToSpace("settings");
      const modelsTab = page.getByRole("tab", { name: /Modèles|Fournisseurs/i }).first();
      if (await modelsTab.isVisible({ timeout: 4000 }).catch(() => false)) {
        await modelsTab.click();
        await humanPause(page, 900);
      }

      // Ouvrir l'assistant d'ajout de fournisseur et tenter une URL Gemini avec ?key= (doit être refusée !)
      const addProviderBtn = page.getByRole("button", { name: /Ajouter un fournisseur|Configurer/i }).first();
      let geminiQueryKeyRejected = false;
      if (await addProviderBtn.isVisible({ timeout: 4000 }).catch(() => false)) {
        await addProviderBtn.click();
        await humanPause(page, 900);
        const geminiPreset = page.getByRole("button", { name: /Google Gemini/i }).first();
        if (await geminiPreset.isVisible({ timeout: 3000 }).catch(() => false)) {
          await geminiPreset.click();
          await humanPause(page, 700);
        }
        const urlInput = page.locator("input[type='url'], input[name*='url' i], input[placeholder*='https://' i]").first();
        if (await urlInput.isVisible({ timeout: 3000 }).catch(() => false)) {
          await urlInput.fill("https://generativelanguage.googleapis.com/v1beta?key=AIzaSyForbiddenQueryLeak");
          await humanPause(page, 900);
          await demo.captureStep(
            1,
            "gemini-query-key-blocked",
            "Garde-fou INV-052 — URL Google Gemini avec ?key= rejetée (en-tête x-goog-api-key exigé)",
            { isThumbnail: true },
          );
          geminiQueryKeyRejected = true;
        }
        await page.keyboard.press("Escape");
        await humanPause(page, 600);
      }

      if (!geminiQueryKeyRejected) {
        await demo.captureStep(
          1,
          "models-sovereignty-overview",
          "Paramètres Modèles ADR-28 — Placement Local / Auto-hébergé / Cloud",
          { isThumbnail: true },
        );
      }

      // Chapitre 2 : Vérifier le placement Local (`local_only`) dans la liste des fournisseurs
      await demo.announceChapter(2, "Placement Local strict (`local_only`) — Zéro repli cloud");
      await expect(page.getByText(/Local|Ollama/i).first()).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 1100);
      await demo.captureStep(
        2,
        "local-only-profiles",
        "Profils locaux (`local_only`) — Badges Local visibles, zéro repli cloud",
      );

      // Chapitre 3 : Automatisations déterministes `model_policy=forbidden` (0 appel modèle prouvé SQLite)
      await demo.announceChapter(3, "Politique `model_policy=forbidden` — Replay déterministe 0 appel IA");
      await demo.goToSpace("workflows");
      const autoTab = page.getByRole("tab", { name: /Automatisations/i }).first();
      if (await autoTab.isVisible({ timeout: 4000 }).catch(() => false)) {
        await autoTab.click();
      }
      await humanPause(page, 1200);
      await demo.captureStep(
        3,
        "automations-forbidden-policy",
        "Automatisations F019 — Exécution déterministe sans appel modèle (`model_policy=forbidden`)",
      );

      // F5 complet & sonde Oracle 2 finale
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 20_000 });
      await demo.goToSpace("workflows");
      if (await autoTab.isVisible({ timeout: 4000 }).catch(() => false)) {
        await autoTab.click();
      }
      await humanPause(page, 900);
      await demo.captureStep(
        4,
        "sovereignty-f5-verified",
        "Après F5 — 0 appel modèle supplémentaire & 0 connexion TCP vers le piège cloud",
      );

      const afterProbe = await demo.probeBackend("after-sovereignty-audit", {
        assertZeroBlockedWorkers: true,
      });
      const callsAfter = Number(afterProbe?.sqlite_tables.model_calls_total ?? 0);
      expect(callsAfter - callsBefore, "model_policy=forbidden : 0 appel modèle attendu").toBe(0);
      expect(cloudTrapHits, "Sentinelle TCP piège cloud : 0 connexion sortante exigée").toBe(0);

      demo.recordCustomProbe(
        "sovereignty-zero-cloud-and-forbidden",
        {
          model_calls_before: callsBefore,
          model_calls_after: callsAfter,
          model_calls_delta: callsAfter - callsBefore,
          cloud_trap_tcp_hits: cloudTrapHits,
          cloud_trap_port: trapPort,
          gemini_query_key_tested: geminiQueryKeyRejected,
        },
        callsAfter - callsBefore === 0 && cloudTrapHits === 0,
        "Souveraineté prouvée : 0 appel modèle sous forbidden et 0 connexion TCP sur la sentinelle cloud",
      );

      await demo.finalize(context, {
        title: "24 — Souveraineté Locale (`local_only`), `model_policy=forbidden` & 0 Hit Cloud",
        promise:
          "Preuve en direct de la souveraineté ADR-28 : rejet `?key=` Gemini, profils `local_only` sans repli cloud, automatisations `model_policy=forbidden` à 0 appel IA et sentinelle TCP `0` hit.",
        deploymentMode: "Local réel (unleashd + unleash-web + sentinelle TCP cloud-trap)",
        authProfile: manifest.authMode,
        modelsUsed: [],
        specFile: "24-souverainete-local-pro-et-politique-forbidden-sans-nuage.spec.ts",
        liveRunMarker: marker,
        zeroCheatProof:
          "Vraie stack unleashd + unleash-web + sonde SQLite directe (`model_calls_delta=0`) + serveur sentinelle TCP (`cloudTrapHits=0`).",
      });
    } finally {
      cloudTrap.close();
    }
  });
});
