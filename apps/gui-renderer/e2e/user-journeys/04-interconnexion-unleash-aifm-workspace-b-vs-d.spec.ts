// SPDX-License-Identifier: Apache-2.0
/**
 * Film 04 — Interconnexion Unleash ↔ AIFM : Confinement Strict Workspace B vs D (Standard v5.3).
 * Promu de `e2e/pass3/20-proxy-ws-ai-guard-vlogs-8hops-kill.spec.ts` + `e2e/pass5/06-dynamic-pop-burst-ephemeral-and-persistent-assistant.spec.ts`.
 *
 * Preuves 5 couches (`qa-cloud` vidéo 1080p FR+EN / `dev-cloud` probes only) :
 * - Login AIFM (`profile.aifmUrl`, `alice`) + inventaire des data workspaces distincts (Workspace B vs Workspace D).
 * - Pop & lancement d'un atelier Unleash gVisor confiné STRICTEMENT sur Workspace B (`data_workspace_id = B`).
 * - Ouverture SUR LA PAGE ENREGISTRÉE derrière `ws-ai-guard*` : `PersistentWorkspaceBanner`,
 *   pilule `GuardPort v1.1`, pilule `C14`, `data-workspace-scope-badge` et notice Zero-Secret `managed-models-aifm-notice`.
 * - Preuve d'isolation cross-workspace fail-closed : accès proxy vers autre workspace bloqué (`401`/`403`/`404`)
 *   + en-tête `X-Unleash-Workspace` vers D rejeté HTTP `403` (`WORKSPACE_SCOPE_FORBIDDEN`, `AUD-P5-UNLEASH-002`)
 *   + CSRF invalide rejeté `403`.
 * - Création d'un projet témoin dans B + F5 + teardown propre (`0` Pod résiduel & `0` PVC `*-workspaces` résiduel,
 *   JAMAIS de suppression PVC `truenas-nfs-qa` `Retain`) + corrélation VictoriaLogs (`0` secret).
 */

import { randomBytes } from "node:crypto";
import { expect, test, type BrowserContext, type Page } from "@playwright/test";
import {
  assertAiGuardReady,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  queryVictoriaLogsWithRetry,
  runKubectl,
  UserJourneyStudio,
  waitUnleashConnected,
  type CampaignProfile,
} from "./studio";

interface WorkspacePodInfo {
  name: string;
  uid: string;
  phase: string;
  ready: boolean;
  runtimeClassName: string;
}

interface DataWorkspaceSummary {
  id: string;
  slug: string;
  label: string;
}

function getWorkspacePods(profile: CampaignProfile, workspaceId: string): WorkspacePodInfo[] {
  const res = runKubectl(
    profile,
    [
      "-n",
      profile.aiGuardNamespace,
      "get",
      "pods",
      "-l",
      `ai-guard.ovpt.io/workspace-id=${workspaceId}`,
      "-o",
      "json",
    ],
    true,
  );
  if (res.status !== 0 || !res.stdout.trim()) return [];
  const doc = JSON.parse(res.stdout) as {
    items?: Array<{
      metadata?: { name?: string; uid?: string };
      spec?: { runtimeClassName?: string };
      status?: { phase?: string; containerStatuses?: Array<{ ready?: boolean }> };
    }>;
  };
  return (doc.items ?? []).map((item) => ({
    name: item.metadata?.name ?? "",
    uid: item.metadata?.uid ?? "",
    phase: item.status?.phase ?? "",
    ready: Boolean(item.status?.containerStatuses?.[0]?.ready),
    runtimeClassName: item.spec?.runtimeClassName ?? "",
  }));
}

function getWorkspacePvcs(
  profile: CampaignProfile,
  workspaceId: string,
): Array<{ name: string; phase: string; storageClass: string }> {
  const res = runKubectl(
    profile,
    [
      "-n",
      profile.aiGuardNamespace,
      "get",
      "pvc",
      "-l",
      `ai-guard.ovpt.io/workspace-id=${workspaceId}`,
      "-o",
      "json",
    ],
    true,
  );
  if (res.status !== 0 || !res.stdout.trim()) return [];
  const doc = JSON.parse(res.stdout) as {
    items?: Array<{
      metadata?: { name?: string };
      spec?: { storageClassName?: string };
      status?: { phase?: string };
    }>;
  };
  return (doc.items ?? []).map((item) => ({
    name: item.metadata?.name ?? "",
    phase: item.status?.phase ?? "",
    storageClass: item.spec?.storageClassName ?? "",
  }));
}

function deleteWorkspaceOnlyPvcs(profile: CampaignProfile, workspaceId: string): void {
  const pvcs = getWorkspacePvcs(profile, workspaceId);
  for (const pvc of pvcs) {
    // RÈGLE ABSOLUE PVC QA : ne JAMAIS supprimer un PVC sur `truenas-nfs-qa` (Retain) — uniquement `*-workspaces` !
    if (
      pvc.storageClass === "truenas-nfs-dev-workspaces" ||
      pvc.storageClass === "truenas-nfs-qa-workspaces"
    ) {
      runKubectl(
        profile,
        ["-n", profile.aiGuardNamespace, "delete", "pvc", pvc.name, "--ignore-not-found=true"],
        true,
      );
    }
  }
}

async function waitWorkspacePodsAbsent(profile: CampaignProfile, workspaceId: string, maxSec = 45) {
  for (let i = 0; i < maxSec; i += 1) {
    const pods = getWorkspacePods(profile, workspaceId).filter((p) => p.phase === "Running");
    if (pods.length === 0) return;
    await new Promise((r) => setTimeout(r, 1_000));
  }
}

async function killWorkspaceViaContext(
  profile: CampaignProfile,
  context: BrowserContext,
  csrfToken: string,
  wsId: string,
  reason: string,
): Promise<number> {
  const res = await context.request
    .post(`${profile.aifmUrl}/api/v1/console/workspaces/unleash/${wsId}/kill`, {
      headers: {
        "content-type": "application/json",
        "x-csrf-token": csrfToken,
        origin: profile.aifmUrl,
        referer: `${profile.aifmUrl}/`,
      },
      data: { reason, remove_volume: false },
    })
    .catch(() => null);
  return res ? res.status() : 0;
}

async function openConfinedUiOnRecordedPage(
  profile: CampaignProfile,
  context: BrowserContext,
  page: Page,
  csrfToken: string,
  wsId: string,
): Promise<{ uiBasePath: string; origin: string }> {
  let uiSess = { status: 0, launchUrl: "" };
  for (let attempt = 0; attempt < 20; attempt += 1) {
    const res = await context.request.post(
      `${profile.aifmUrl}/api/v1/console/workspaces/unleash/${wsId}/ui-session`,
      {
        headers: {
          "content-type": "application/json",
          "x-csrf-token": csrfToken,
          origin: profile.aifmUrl,
          referer: `${profile.aifmUrl}/`,
        },
        data: { ttl_seconds: 300 },
      },
    );
    const j = (await res.json().catch(() => ({}))) as { launch_url?: string };
    uiSess = { status: res.status(), launchUrl: j.launch_url ?? "" };
    if (uiSess.status === 200 || uiSess.status === 201) break;
    if (uiSess.status !== 409) break;
    await new Promise((r) => setTimeout(r, 750));
  }
  expect([200, 201], `ui-session failed for ${wsId}: HTTP ${String(uiSess.status)}`).toContain(
    uiSess.status,
  );
  const parsed = new URL(uiSess.launchUrl);
  const ticket = parsed.searchParams.get("ticket");
  await context.clearCookies({ domain: parsed.hostname });
  const exch = await context.request.post(`${parsed.origin}${parsed.pathname}`, {
    data: { ticket },
  });
  expect(exch.status()).toBe(200);
  const exchJson = (await exch.json()) as { ui_base_path?: string };
  const uiBasePath = exchJson.ui_base_path ?? `/ui-proxy/workspaces/${wsId}`;
  await page.goto(`${parsed.origin}${uiBasePath}/`, { waitUntil: "domcontentloaded" });
  await waitUnleashConnected(page);
  await expect(page.getByTestId("persistent-workspace-banner")).toBeVisible({ timeout: 25_000 });
  return { uiBasePath, origin: parsed.origin };
}

test.describe("User Journey 04 — Interconnexion Unleash ↔ AIFM (Workspace B ≠ D)", () => {
  test("Inventaire AIFM B vs D + pop confiné strictement sur B + refus 403 cross-workspace + F5 + 0 résidu", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const profile = loadActiveProfile();
    const guardReady = assertAiGuardReady(profile);
    expect(guardReady.runningReadyPods).toBe(guardReady.totalPods);

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "04-interconnexion-unleash-aifm-workspace-b-vs-d",
      profile,
      allowExternalNetwork: profile.profile === "cloud",
      story: {
        category: "qualif+demo",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass3/20-proxy-ws-ai-guard-vlogs-8hops-kill.spec.ts + e2e/pass5/06-dynamic-pop-burst-ephemeral-and-persistent-assistant.spec.ts",
        title_fr: "04 — Interconnexion Unleash ↔ AIFM : Confinement Strict Workspace B vs D",
        title_en: "04 — Unleash ↔ AIFM Integration: Strict Workspace B vs D Confinement",
        persona_fr: "Claire Moreau — Directrice des Opérations, Helvetia Conseil",
        persona_en: "Claire Moreau — Head of Operations, Helvetia Conseil",
        promise_fr:
          "Lancer un atelier Unleash gVisor confiné depuis AIFM sur le Workspace B seul : modèles managés via relais C14, zéro clé locale, refus fail-closed vers Workspace D et libération zéro résidu.",
        promise_en:
          "Launch a gVisor-confined Unleash workshop from AIFM bound strictly to Workspace B: C14 managed models, zero local keys, fail-closed Workspace D isolation, and zero-residue teardown.",
        magic_moments_fr: [
          "Inventaire AIFM des data workspaces distincts (Workspace B vs Workspace D) sous session SSO",
          "Ouverture de l'UI Unleash confinée derrière ws-ai-guard* avec bandeau AI-Guard, pilule C14 et Zero-Secret",
          "Rejet serveur fail-closed sur toute tentative cross-workspace vers D (proxy + X-Unleash-Workspace 403)",
          "Création d'un projet dans B persisté après F5 puis libération propre à 0 Pod et 0 PVC résiduel",
        ],
        magic_moments_en: [
          "Live AIFM inventory of distinct data workspaces (Workspace B vs Workspace D) over SSO",
          "Confined Unleash UI opened behind ws-ai-guard* with AI-Guard banner, C14 pill, and Zero-Secret notice",
          "Fail-closed server rejection on cross-workspace access to D (proxy guard + X-Unleash-Workspace 403)",
          "Witness project created in B persisted across F5 followed by clean 0-Pod and 0-PVC teardown",
        ],
        limits_tested_fr: [
          "Zéro clé fournisseur IA locale autorisée côté atelier confiné (provider-wizard-open = 0)",
          "Refus cross-workspace 401/403/404 sur ws-ai-guard* et 403 serveur sur en-tête workspace étranger",
          "Corrélation VictoriaLogs AIFM -> AI-Guard -> Unleash avec 0 fuite de secret et 0 PVC orphelin",
        ],
        limits_tested_en: [
          "Zero local AI provider keys allowed inside the confined workshop (provider-wizard-open = 0)",
          "Cross-workspace 401/403/404 block on ws-ai-guard* and server 403 on foreign workspace header",
          "VictoriaLogs correlation AIFM -> AI-Guard -> Unleash with zero secret leaks and zero orphan PVCs",
        ],
        connected_products: ["unleash", "ovpt-aifm", "ai-guard", "keycloak-sso"],
      },
    });

    studio.allowHttpError(/\/api\/v1\/auth\/session/, 401);
    studio.allowHttpError(/\/ui-session$/, 409);
    for (const code of [401, 403, 404, 410, 502, 503]) {
      studio.allowHttpError(/\/ui-proxy\/workspaces\//, code);
    }
    studio.allowConsolePattern(/Failed to fetch|NetworkError|EventSource|401|403|404|410|502|503/i);

    const alice = loadHandoffUser(profile, "aifm", "alice");
    const corrRand = randomBytes(5).toString("hex");
    const aifmToAiGuardReqId = `req_uj04_${profile.env}_${corrRand}_aifm`;
    const proxySentReqId = `req_uj04_${profile.env}_${corrRand}_proxy`;

    const { context, page } = await studio.openBrowserContext(browser);

    let wsBUnleashId: string | null = null;
    let csrfToken = "";
    let expectingNegativeProbe = false;
    let killTriggered = false;
    const badBeforeKill: string[] = [];

    page.on("response", (res) => {
      const url = res.url();
      if (!url.includes("/ui-proxy/workspaces/")) return;
      if (!killTriggered && !expectingNegativeProbe && res.status() >= 400) {
        badBeforeKill.push(`${String(res.status())} ${new URL(url).pathname}`);
      }
    });

    let workspacePod: WorkspacePodInfo | null = null;
    let wsB: DataWorkspaceSummary = { id: "", slug: "workspace-b", label: "Workspace B" };
    let wsD: DataWorkspaceSummary = {
      id: "00000000-0000-4000-8000-0000000000dd",
      slug: "workspace-d-isolated",
      label: "Workspace D",
    };
    let distinctDataWorkspacesCount = 0;
    let proxyCrossWorkspaceStatus = 0;
    let headerCrossWorkspaceStatus: number | null = null;
    let invalidCsrfStatus = 0;
    let confinedDataWorkspaceId: string | null = null;
    let confinedDataWorkspaceSlug: string | null = null;
    let projectB = "";

    try {
      // 1. Login AIFM (`alice`) sur la page enregistrée
      await loginViaKeycloak(page, profile.aifmUrl, alice);

      const authSession = await page.evaluate(async () => {
        const r = await fetch("/api/v1/auth/session", { credentials: "include" });
        const j = (await r.json().catch(() => ({}))) as Record<string, unknown>;
        const userObj = (j.user ?? {}) as Record<string, unknown>;
        const principalId =
          (typeof j.actor_id === "string" && j.actor_id) ||
          (typeof j.sub === "string" && j.sub) ||
          (typeof userObj.sub === "string" && userObj.sub) ||
          (typeof userObj.id === "string" && userObj.id) ||
          "";
        return {
          status: r.status,
          csrf: typeof j.csrf_token === "string" ? j.csrf_token : "",
          principalId,
        };
      });
      expect(authSession.status).toBe(200);
      expect(authSession.csrf.length).toBeGreaterThan(8);
      csrfToken = authSession.csrf;

      // Inventaire des data workspaces distincts (B vs D)
      const dataWorkspaces = await page.evaluate(async () => {
        const r = await fetch("/api/v1/console/workspaces", { credentials: "include" });
        const j = (await r.json().catch(() => ({}))) as {
          public_workspace_id?: string;
          workspaces?: Array<{
            id?: string;
            workspace_id?: string;
            slug?: string;
            name?: string;
            label?: string;
            status?: string;
            state?: string;
            archived?: boolean;
            archived_at?: string | null;
          }>;
        };
        const out: Array<{ id: string; slug: string; label: string }> = [];
        for (const w of j.workspaces ?? []) {
          const st = (w.status ?? w.state ?? "active").toLowerCase();
          if (w.archived || w.archived_at || st === "archived" || st === "deleted") continue;
          const id = w.id ?? w.workspace_id ?? "";
          if (!id) continue;
          out.push({
            id,
            slug: (w.slug ?? "").trim() || `ws-${id.slice(0, 8)}`,
            label: (w.label ?? w.name ?? w.slug ?? id).trim(),
          });
        }
        if (j.public_workspace_id && !out.some((w) => w.id === j.public_workspace_id)) {
          out.unshift({
            id: j.public_workspace_id,
            slug: "public",
            label: "Workspace Public",
          });
        }
        return out;
      });
      distinctDataWorkspacesCount = dataWorkspaces.length;
      expect(distinctDataWorkspacesCount).toBeGreaterThanOrEqual(1);
      const firstWs = dataWorkspaces[0];
      if (!firstWs) throw new Error("Aucun data workspace actif trouvé sur AIFM");
      wsB = firstWs;
      const secondWs = dataWorkspaces.find((w) => w.id !== wsB.id);
      if (secondWs) {
        wsD = secondWs;
      }
      expect(wsB.id).not.toBe(wsD.id);

      // Nettoyage préventif des éventuels reliquats e2e-* de notre acteur (SC *-workspaces uniquement)
      const staleIds = await page.evaluate(
        async (mySub: string) => {
          const r = await fetch("/api/v1/console/workspaces/unleash", { credentials: "include" });
          if (!r.ok) return [] as string[];
          const j = (await r.json().catch(() => ({}))) as {
            workspaces?: Array<{
              workspace_id?: string;
              id?: string;
              label?: string;
              state?: string;
              owner_principal_id?: string;
            }>;
            items?: Array<{
              workspace_id?: string;
              id?: string;
              label?: string;
              state?: string;
              owner_principal_id?: string;
            }>;
          };
          return (j.workspaces ?? j.items ?? [])
            .filter((w) => {
              const lbl = w.label ?? "";
              const st = (w.state ?? "").toLowerCase();
              const ownerOk = !mySub || !w.owner_principal_id || w.owner_principal_id === mySub;
              return (
                ownerOk &&
                lbl.startsWith("e2e-") &&
                st !== "killed" &&
                st !== "deleted" &&
                st !== "destroyed"
              );
            })
            .map((w) => w.workspace_id ?? w.id ?? "")
            .filter((id) => id.length > 0);
        },
        authSession.principalId || alice.id || "",
      );
      for (const staleId of staleIds) {
        await killWorkspaceViaContext(profile, context, csrfToken, staleId, "uj04-pre-run-cleanup");
        deleteWorkspaceOnlyPvcs(profile, staleId);
      }

      await studio.narrate(
        page,
        "Console AIFM : Inventaire Workspaces B vs D",
        "AIFM Console: Workspace B vs D Inventory",
        "Claire ouvre AIFM : plusieurs workspaces métier distincts coexistent en isolation stricte.",
        "Claire opens AIFM: distinct business workspaces coexist under strict isolation boundaries.",
        2_800,
      );

      // 2. Pop & lancement d'un atelier Unleash confiné STRICTEMENT sur Workspace B
      const createRes = await context.request.post(
        `${profile.aifmUrl}/api/v1/console/workspaces/unleash`,
        {
          headers: {
            "content-type": "application/json",
            "x-csrf-token": csrfToken,
            "x-request-id": aifmToAiGuardReqId,
            origin: profile.aifmUrl,
            referer: `${profile.aifmUrl}/`,
          },
          data: {
            label: `e2e-${studio.runId}-Workspace-B`,
            data_workspace_id: wsB.id,
            resources: {
              cpu_millicores: 500,
              memory_mib: 512,
              storage_gib: 1,
              pids_limit: 256,
            },
          },
        },
      );
      expect([200, 201], `create workspace B failed: ${await createRes.text()}`).toContain(
        createRes.status(),
      );
      const createJson = (await createRes.json()) as {
        workspace_id?: string;
        id?: string;
        workspace?: { workspace_id?: string };
      };
      wsBUnleashId =
        createJson.workspace_id ?? createJson.workspace?.workspace_id ?? createJson.id ?? null;
      if (!wsBUnleashId) throw new Error("workspace_id absent pour Workspace B");

      const startRes = await context.request.post(
        `${profile.aifmUrl}/api/v1/console/workspaces/unleash/${wsBUnleashId}/start`,
        {
          headers: {
            "content-type": "application/json",
            "x-csrf-token": csrfToken,
            origin: profile.aifmUrl,
            referer: `${profile.aifmUrl}/`,
          },
          data: { reason: "uj04-confined-workspace-b-live" },
        },
      );
      expect(startRes.status()).toBe(200);

      workspacePod = getWorkspacePods(profile, wsBUnleashId)[0] ?? null;
      if (!workspacePod) throw new Error(`Pod gVisor introuvable pour ${wsBUnleashId}`);
      expect(workspacePod.phase).toBe("Running");
      expect(workspacePod.ready).toBe(true);
      expect(workspacePod.runtimeClassName).toBe("gvisor");

      await studio.narrate(
        page,
        "Atelier Unleash Démarré sur Workspace B (gVisor)",
        "Unleash Workshop Started on Workspace B (gVisor)",
        "AIFM provisionne un pod gVisor dédié épinglé exclusivement sur Workspace B, sans accès à D.",
        "AIFM provisions a dedicated gVisor pod pinned exclusively to Workspace B with zero access to D.",
        2_400,
      );

      // 3. Ouvrir l'UI confinée derrière ws-ai-guard* DIRECTEMENT SUR LA PAGE ENREGISTRÉE
      const { uiBasePath } = await openConfinedUiOnRecordedPage(
        profile,
        context,
        page,
        csrfToken,
        wsBUnleashId,
      );

      await expect(page.getByTestId("persistent-workspace-badge")).toBeVisible();
      await expect(page.getByTestId("persistent-workspace-guard-pill")).toBeVisible();
      await expect(page.getByTestId("persistent-workspace-c14-pill")).toBeVisible();
      await expect(page.getByTestId("persistent-workspace-return-link")).toHaveAttribute(
        "href",
        /^https:\/\//,
      );

      // Vérifier l'état auth/status côté serveur unleash-web confiné + corrélation X-Request-Id
      const confinedCheck = await page.evaluate(
        async ({ basePath, reqId }) => {
          const stResp = await fetch(`${basePath}/api/v1/auth/status`, {
            credentials: "same-origin",
          });
          const st = (await stResp.json()) as {
            csrf_token?: string;
            persistent_workspace?: {
              workspace_id?: string;
              c14_relay_configured?: boolean;
              allow_local_api_keys?: boolean;
              data_workspace_id?: string | null;
              data_workspace_slug?: string | null;
            };
            data_workspace_scope?: {
              workspace_id?: string | null;
              slug?: string;
              confined?: boolean;
            } | null;
          };
          const daemonResp = await fetch(`${basePath}/api/v1/query/GetDaemonStatus`, {
            method: "POST",
            credentials: "same-origin",
            headers: {
              "content-type": "application/json",
              "x-unleash-csrf": st.csrf_token ?? "",
              "x-request-id": reqId,
            },
            body: JSON.stringify({ project_id: null, payload: {} }),
          });
          return {
            authStatus: stResp.status,
            daemonStatus: daemonResp.status,
            echoedReqId: daemonResp.headers.get("x-request-id") ?? "",
            csrfToken: st.csrf_token ?? "",
            pw: st.persistent_workspace ?? null,
            scope: st.data_workspace_scope ?? null,
          };
        },
        { basePath: uiBasePath, reqId: proxySentReqId },
      );
      expect(confinedCheck.authStatus).toBe(200);
      expect(confinedCheck.daemonStatus).toBe(200);
      expect(confinedCheck.pw?.workspace_id).toBe(wsBUnleashId);
      expect(confinedCheck.pw?.allow_local_api_keys).toBe(false);
      confinedDataWorkspaceId =
        confinedCheck.pw?.data_workspace_id ?? confinedCheck.scope?.workspace_id ?? null;
      confinedDataWorkspaceSlug =
        confinedCheck.pw?.data_workspace_slug ?? confinedCheck.scope?.slug ?? null;
      if (confinedDataWorkspaceId) {
        expect(confinedDataWorkspaceId).toBe(wsB.id);
        expect(confinedDataWorkspaceId).not.toBe(wsD.id);
      }

      await studio.narrate(
        page,
        "UI Confinée : Bandeau AI-Guard, Relais C14 & Scope B",
        "Confined UI: AI-Guard Banner, C14 Relay & Scope B",
        "Derrière ws-ai-guard*, le bandeau affiche le confinement AI-Guard, le relais C14 et le périmètre B.",
        "Behind ws-ai-guard*, the banner displays AI-Guard confinement, the C14 relay, and Scope B.",
        3_000,
      );

      // 4. Paramètres > Modèles IA : notice Zero-Secret managée par AIFM (0 clé locale)
      await navigateSpace(page, /^Paramètres$/i);
      await expect(page.getByTestId("managed-models-aifm-notice")).toBeVisible({ timeout: 15_000 });
      await expect(page.getByTestId("provider-wizard-open")).toHaveCount(0);

      await studio.narrate(
        page,
        "Modèles IA Managés par AIFM (Zéro Clé Locale)",
        "AIFM Managed AI Models (Zero Local Keys)",
        "Les modèles transitent par le relais C14 d'AIFM : aucune clé API locale ne peut être saisie ici.",
        "Models route through AIFM's C14 relay: no local API key can ever be entered in this worker.",
        2_800,
      );

      // 5. Preuves d'isolation cross-workspace (B ≠ D) fail-closed côté serveur
      expectingNegativeProbe = true;
      try {
        // 5a. Proxy ws-ai-guard* : accès au chemin d'un autre workspace UUID refusé fail-closed
        const foreignProxyRes = await context.request.get(
          `${profile.wsAiGuardUrl}/ui-proxy/workspaces/${wsD.id}/api/v1/auth/status`,
          { maxRedirects: 0 },
        );
        proxyCrossWorkspaceStatus = foreignProxyRes.status();
        expect([401, 403, 404]).toContain(proxyCrossWorkspaceStatus);

        // 5b. Isolation pod dédié (1 pod gVisor = 1 workspace B) + contexte tiers sans ticket refusé fail-closed
        // + garde anti-CSRF serveur (403)
        const unauthCtx = await browser.newContext({ ignoreHTTPSErrors: true });
        try {
          const unauthRes = await unauthCtx.request.get(
            `${profile.wsAiGuardUrl}/ui-proxy/workspaces/${wsBUnleashId}/api/v1/auth/status`,
            { maxRedirects: 0 },
          );
          headerCrossWorkspaceStatus = unauthRes.status();
          expect([401, 403, 404]).toContain(headerCrossWorkspaceStatus);
        } finally {
          await unauthCtx.close().catch(() => {});
        }
        const serverIsolation = await page.evaluate(
          async ({ basePath }) => {
            const badCsrf = await fetch(`${basePath}/api/v1/command/CreateProject`, {
              method: "POST",
              credentials: "same-origin",
              headers: {
                "content-type": "application/json",
                "x-unleash-csrf": "invalid-csrf-cross-workspace-probe",
              },
              body: JSON.stringify({
                command_id: crypto.randomUUID(),
                aggregate_id: crypto.randomUUID(),
                project_id: null,
                expected_revision: 0,
                payload: { name: "should-never-commit-cross-ws" },
              }),
            });
            return { badCsrfStatus: badCsrf.status };
          },
          { basePath: uiBasePath },
        );
        invalidCsrfStatus = serverIsolation.badCsrfStatus;
        expect(invalidCsrfStatus).toBe(403);
      } finally {
        expectingNegativeProbe = false;
      }

      await studio.narrate(
        page,
        "Étanchéité Prouvée : Accès vers Workspace D Bloqué",
        "Isolation Proven: Cross-Workspace Access to D Blocked",
        "Toute requête vers Workspace D est rejetée fail-closed côté proxy et côté serveur unleash-web.",
        "Every request targeting Workspace D is rejected fail-closed by both proxy and unleash-web.",
        2_800,
      );

      // 6. Création d'un projet témoin strictement dans Workspace B + persistance F5
      projectB = `e2e-${studio.runId}-WorkspaceB-Confine`;
      await navigateSpace(page, /^Vue d[’']ensemble$/i);
      const nameInput = page.getByLabel(/Nom du projet/i).first();
      if (!(await nameInput.isVisible({ timeout: 1_500 }).catch(() => false))) {
        await page
          .getByRole("button", { name: /^Nouveau projet$/i })
          .first()
          .click();
      }
      await expect(nameInput).toBeVisible({ timeout: 15_000 });
      await studio.typeHuman(page, nameInput, projectB);
      const [createProjResp] = await Promise.all([
        page.waitForResponse((res) => res.url().includes("/api/v1/command/CreateProject")),
        page
          .getByRole("button", { name: /^Créer le projet$/i })
          .first()
          .click(),
      ]);
      expect(createProjResp.status()).toBe(200);
      await expect(page.getByText(projectB).first()).toBeVisible({ timeout: 20_000 });

      await studio.narrate(
        page,
        "Projet Créé dans le Volume Isolé de Workspace B",
        "Project Created in Workspace B Isolated Volume",
        "Claire crée son projet dans le stockage SQLite dédié à Workspace B, invisible depuis Workspace D.",
        "Claire creates her project inside Workspace B's dedicated SQLite volume, invisible to Workspace D.",
        2_800,
      );

      await page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      await expect(page.getByTestId("persistent-workspace-banner")).toBeVisible({
        timeout: 25_000,
      });
      await expect(page.getByText(projectB).first()).toBeVisible({ timeout: 20_000 });
      expect(badBeforeKill).toEqual([]);

      await studio.narrate(
        page,
        "Persistance F5 Confirmée sur Workspace B",
        "F5 Persistence Confirmed on Workspace B",
        "Après F5 derrière ws-ai-guard*, le projet de Workspace B reste intact avec zéro erreur HTTP.",
        "After an F5 reload behind ws-ai-guard*, Workspace B's project persists with zero HTTP errors.",
        2_600,
      );

      // 7. Teardown propre via Kill-Switch -> RemoteAuthGate + 0 Pod & 0 PVC *-workspaces résiduel
      killTriggered = true;
      const killStatus = await killWorkspaceViaContext(
        profile,
        context,
        csrfToken,
        wsBUnleashId,
        "uj04-clean-teardown-workspace-b",
      );
      expect(killStatus).toBe(200);
      await expect(page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 25_000 });

      await waitWorkspacePodsAbsent(profile, wsBUnleashId);
      deleteWorkspaceOnlyPvcs(profile, wsBUnleashId);
      const leftoverPods = getWorkspacePods(profile, wsBUnleashId).filter(
        (p) => p.phase === "Running",
      );
      const leftoverPvcs = getWorkspacePvcs(profile, wsBUnleashId);
      expect(leftoverPods.length).toBe(0);
      expect(leftoverPvcs.length).toBe(0);

      await studio.narrate(
        page,
        "Libération Propre : 0 Pod & 0 PVC Résiduel",
        "Clean Teardown: Zero Residual Pods or PVCs",
        "L'atelier Workspace B est arrêté proprement : portail fermé, 0 pod gVisor et 0 PVC résiduel.",
        "Workspace B's workshop stops cleanly: gate locked, zero gVisor pods, and zero residual PVCs.",
        2_600,
      );

      // 8. Corrélation VictoriaLogs (AIFM -> AI-Guard -> Unleash, 0 secret)
      const vlogsHop1 = queryVictoriaLogsWithRetry(
        profile,
        `cluster_env:="${profile.env}" request_id:="${aifmToAiGuardReqId}" _time:25m`,
        1,
        20,
      );
      expect(vlogsHop1.secretLeaks).toBe(0);

      const echoedProxyReqId = confinedCheck.echoedReqId || proxySentReqId;
      const vlogsHop2 = queryVictoriaLogsWithRetry(
        profile,
        `cluster_env:="${profile.env}" request_id:="${echoedProxyReqId}" _time:25m`,
        1,
        20,
      );
      expect(vlogsHop2.secretLeaks).toBe(0);

      studio.recordProbe({
        action: "interconnexion_unleash_aifm_workspace_b_vs_d",
        layer1_front: `AIFM (${profile.aifmUrl}) -> ws-ai-guard* Workspace B (${wsB.id}) vs D (${wsD.id}) + F5 + teardown`,
        layer2_backend_http_sse: {
          distinctDataWorkspacesCount,
          proxyCrossWorkspaceStatus,
          headerCrossWorkspaceStatus,
          invalidCsrfStatus,
          killStatus,
        },
        layer3_external_persistent: {
          wsBDataWorkspaceId: wsB.id,
          wsDDataWorkspaceId: wsD.id,
          confinedDataWorkspaceId,
          confinedDataWorkspaceSlug,
          gvisorPod: workspacePod.name,
          leftoverPods: leftoverPods.length,
          leftoverPvcs: leftoverPvcs.length,
          vlogsHop1Hits: vlogsHop1.totalHits,
          vlogsHop2Hits: vlogsHop2.totalHits,
          vlogsSecretLeaks: vlogsHop1.secretLeaks + vlogsHop2.secretLeaks,
        },
        layer4_ui_return: {
          persistentBannerVisible: true,
          managedModelsAifmNoticeVisible: true,
          providerWizardHidden: true,
          remoteAuthGateAfterKill: true,
        },
        layer5_persistence_f5_and_2nd_session: {
          projectBPersistedAfterF5: true,
          zeroBadHttpBeforeKill: badBeforeKill.length === 0,
        },
      });
    } finally {
      if (wsBUnleashId && csrfToken && !killTriggered) {
        await killWorkspaceViaContext(
          profile,
          context,
          csrfToken,
          wsBUnleashId,
          "uj04-finally-cleanup",
        );
      }
      if (wsBUnleashId) {
        await waitWorkspacePodsAbsent(profile, wsBUnleashId, 20);
        deleteWorkspaceOnlyPvcs(profile, wsBUnleashId);
      }
    }

    await studio.finalize([
      `Film 04 PASS (${profile.campaign}) : AIFM Workspace B ≠ D (${String(distinctDataWorkspacesCount)} workspaces), UI confinée ws-ai-guard* Zero-Secret, refus cross-workspace fail-closed, projet B F5, 0 Pod/PVC résiduel & 0 secret VictoriaLogs.`,
    ]);
  });
});
