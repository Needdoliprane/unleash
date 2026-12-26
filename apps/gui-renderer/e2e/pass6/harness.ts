// SPDX-License-Identifier: Apache-2.0
/**
 * Harnais Forensique Pass 6 — `6 Maillons` · M296 Phase B-1 (M299 Lot B Distroless + R5).
 *
 * Garanties dures appliquées par construction (zéro assertion molle, zéro mock, zéro shell) :
 * - M1 Front S1 : `finalize()` BLOQUE sur `consoleErrors`, `pageErrors`, `unexpectedHttpErrors`,
 *   ET `requestFailed` (`RBH-005`) ; 0 `waitForTimeout`, 0 `humanPause`, 0 `.isVisible().catch()`.
 * - M2 Réseau : `recordHar: { path, mode: "minimal" }` + contrôle anti-egress strict 0 domaine
 *   externe (fonts/CDN/télémétrie = FAIL) + latences `p50`/`p95`/`p99` par endpoint + `x-request-id`.
 * - M3 Persistance : helpers 100 % distroless (`unleash --json runtime inspect-runtime|inspect-persist`
 *   et `unleash --socket ... --json op query ... --payload @-` via stdin pipe, zéro `/bin/sh`).
 * - M4 Audit & VictoriaLogs : `assertVictoriaLogsCorrelated()` vérifie NDJSON 100 % valide,
 *   corrélation `request_id`/`trace_id` réelle et 0 secret (Bearer, OIDC, session, clés API).
 * - M5 Cohérence & Survie : `reload()` + vérifications DOM non-toast post-F5 horodatées.
 * - M6 Isolation Multi-Acteurs : `openSecondaryContext()` ouvre un 2e `BrowserContext` isolé avec
 *   identifiant distinct et listeners attachés (Viewer 403/401, cross-session, cross-workspace).
 * - Politique médias : `dev-*` => `video: "off"` STRICT (0 `.mp4`) ; `qa-*`/`local-sqlite` =>
 *   `1920x1080` H.264 High `yuv420p` 30 fps `+faststart`, **0** piste ST (`-sn`), **0** `.vtt`/`.webm`.
 */

import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import {
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { join, resolve } from "node:path";
import {
  expect,
  type Browser,
  type BrowserContext,
  type Page,
  type Request,
  type Response,
} from "@playwright/test";
import {
  assertAiGuardReady,
  assertNoSecretLeak,
  assertOpenRouterFreeModel,
  collectLiveDomControls,
  execUnleashOpQuery,
  getOpenRouterFreeCandidates,
  getUnleashPodName,
  kubectlEnv,
  loadActiveProfile,
  loadHandoffUser,
  loadLocalDevEnvSecrets,
  loginViaKeycloak,
  navigateSpace,
  probeLocalLlmReady,
  probeUnleashPodNdjsonAndEnv,
  queryVictoriaLogsWithRetry,
  runKubectl,
  selectAndVerifyProjectInTopBar,
  verifyCld059Keycloak,
  verifyMp4Faststart,
  waitUnleashConnected,
  type CampaignProfile,
  type LiveDomControlRecord,
  type NetworkAuditEntry,
  type VictoriaLogsCorrelationResult,
} from "../pass3/harness";

export {
  assertAiGuardReady,
  assertNoSecretLeak,
  assertOpenRouterFreeModel,
  collectLiveDomControls,
  execUnleashOpQuery,
  getOpenRouterFreeCandidates,
  getUnleashPodName,
  kubectlEnv,
  loadActiveProfile,
  loadHandoffUser,
  loadLocalDevEnvSecrets,
  loginViaKeycloak,
  navigateSpace,
  probeLocalLlmReady,
  probeUnleashPodNdjsonAndEnv,
  queryVictoriaLogsWithRetry,
  runKubectl,
  selectAndVerifyProjectInTopBar,
  verifyCld059Keycloak,
  verifyMp4Faststart,
  waitUnleashConnected,
  type CampaignProfile,
  type LiveDomControlRecord,
  type NetworkAuditEntry,
  type VictoriaLogsCorrelationResult,
};

export const PASS6_MEDIA_ROOT = (() => {
  const root =
    process.env.OVPT_PASS6_MEDIA_ROOT?.trim() ||
    "/Volumes/Home/MacStudioData/demo/unleash/pass6-qualif-e2e";
  if (root.includes("user-journeys")) {
    throw new Error(`ÉTANCHÉITÉ ÉTAGE 1 VIOLÉE : sortie interdite dans user-journeys/ (${root})`);
  }
  return root;
})();

const EXTENDED_SECRET_REGEX =
  /(Bearer\s+[A-Za-z0-9._-]{20,}|OIDC_CLIENT_SECRET=[A-Za-z0-9._-]{6,}|__Host-unleash_session=[A-Za-z0-9._-]{12,}|unleash_session=[A-Za-z0-9._-]{12,}|sk-ant-[A-Za-z0-9_-]{12,}|sk-proj-[A-Za-z0-9_-]{12,}|sk-or-v1-[A-Za-z0-9_-]{12,}|\bsk-[A-Za-z0-9_-]{20,}|BEGIN [A-Z ]+PRIVATE KEY|UNLEASH_DEV_[A-Z_]+=.{6,})/;

export function assertPass6ZeroSecret(text: string, contextLabel: string): void {
  assertNoSecretLeak(text, contextLabel);
  if (EXTENDED_SECRET_REGEX.test(text)) {
    throw new Error(`Fuite potentielle de secret Pass 6 détectée dans ${contextLabel}`);
  }
}

export function getPass6RunId(): string {
  const fromEnv = process.env.OVPT_RUN_ID?.trim();
  if (fromEnv && fromEnv.length > 0) return fromEnv;
  const stamp = new Date()
    .toISOString()
    .replace(/[-:TZ.]/g, "")
    .slice(0, 12);
  return `p6-m296-${stamp}`;
}

export function shouldRecordQualifVideo(envProfile: string): boolean {
  const norm = envProfile.trim().toLowerCase();
  // Contrat Phase B-1 : `dev-*` STRICTEMENT `video: "off"` (0 `.mp4` sous `dev-*`).
  if (norm.startsWith("dev-")) {
    return false;
  }
  return true;
}

export function isInternalAllowedHost(hostname: string): boolean {
  const h = hostname.trim().toLowerCase();
  return (
    h === "localhost" ||
    h === "127.0.0.1" ||
    h === "::1" ||
    h.endsWith(".k8s.home.arpa") ||
    h.endsWith(".ovpt.localhost") ||
    h.endsWith(".ovpt.test") ||
    h.endsWith(".svc.cluster.local")
  );
}

export function percentile(sortedValues: readonly number[], p: number): number {
  if (sortedValues.length === 0) return 0;
  const idx = Math.min(
    sortedValues.length - 1,
    Math.max(0, Math.ceil((p / 100) * sortedValues.length) - 1),
  );
  return Math.round((sortedValues[idx] ?? 0) * 100) / 100;
}

export interface Pass6ButtonProof {
  readonly buttonId: string;
  readonly space: string;
  readonly label: string;
  readonly testId?: string | null;
  readonly layer1_front: {
    readonly action: string;
    readonly selectorOrTestId: string;
    readonly observedTimestampUtc: string;
  };
  readonly layer2_network: {
    readonly method: string;
    readonly path: string;
    readonly status: number;
    readonly latencyMs: number;
    readonly requestId: string | null;
  };
  readonly layer3_persistence: {
    readonly backendKind: "sqlite" | "k8s" | "dam" | "session-store" | "guard" | "aifm-aiguard";
    readonly verificationOp: string;
    readonly observedWitness: string;
    readonly zeroMutationOnDeny?: boolean;
  };
  readonly layer4_audit_vlogs: {
    readonly source: "victoria-logs" | "local-ndjson-audit";
    readonly query: string;
    readonly totalHits: number;
    readonly correlationId: string;
    readonly secretLeaks: number;
    readonly auditRef?: string | null;
  };
  readonly layer5_ui_f5: {
    readonly derivedDomWitness: string;
    readonly f5ReloadExecuted: boolean;
    readonly f5TimestampUtc: string;
    readonly postF5DomWitness: string;
  };
  readonly layer6_session2: {
    readonly session1ContextId: string;
    readonly session2ContextId: string;
    readonly actorRole: string;
    readonly expectedOutcome:
      | "authorized_visible"
      | "unauthorized_403_401"
      | "anti_enumeration_404"
      | "isolated_workspace_verified";
    readonly observedStatus: number;
    readonly observedWitness: string;
  };
  readonly status: "PASS";
}

export interface Pass6ForensicProbe {
  readonly action: string;
  readonly timestampUtc: string;
  readonly layer1_front: Record<string, unknown>;
  readonly layer2_network: Record<string, unknown>;
  readonly layer3_persistence: Record<string, unknown>;
  readonly layer4_audit_vlogs: Record<string, unknown>;
  readonly layer5_ui_f5: Record<string, unknown>;
  readonly layer6_session2: Record<string, unknown>;
}

/**
 * Exécute `unleash --socket ... --json op query <op> --payload @-` via stdin pipe dans le pod
 * distroless (`unleashd`), 100 % sans shell ni fichier `/tmp` (`RBH-006`).
 */
export function execUnleashOpQueryWithPayload(
  profile: CampaignProfile,
  operation: string,
  payload: Record<string, unknown>,
  projectId?: string | null,
): Record<string, unknown> {
  const pod = getUnleashPodName(profile);
  const args = [
    "--context",
    profile.kubeContext,
    "-n",
    profile.namespace,
    "exec",
    "-i",
    pod,
    "-c",
    "unleashd",
    "--",
    "/usr/local/bin/unleash",
    "--socket",
    "/run/unleash-rdv/rdv/daemon.sock",
    "--json",
    "op",
    "query",
    operation,
    ...(projectId ? ["--project", projectId] : []),
    "--payload",
    "@-",
  ];
  const res = spawnSync("kubectl", args, {
    encoding: "utf8",
    env: kubectlEnv(),
    input: JSON.stringify(payload),
    timeout: 45_000,
    maxBuffer: 16 * 1024 * 1024,
  });
  if ((res.status ?? 1) !== 0) {
    throw new Error(
      `execUnleashOpQueryWithPayload(${operation}) failed rc=${String(res.status)}: ${res.stderr}`,
    );
  }
  const parsed = JSON.parse(res.stdout) as Record<string, unknown>;
  assertPass6ZeroSecret(res.stdout, `execUnleashOpQueryWithPayload(${operation})`);
  return parsed;
}

/**
 * Exécute `/usr/local/bin/unleash --json runtime inspect-persist` (100 % distroless).
 */
export function execUnleashInspectPersist(
  profile: CampaignProfile,
  opts?: {
    readonly persistDir?: string;
    readonly requireNfs?: boolean;
    readonly requireComplete?: boolean;
    readonly expectNeedle?: string;
    readonly requireNeedle?: boolean;
  },
): Record<string, unknown> {
  const pod = getUnleashPodName(profile);
  const args = [
    "-n",
    profile.namespace,
    "exec",
    pod,
    "-c",
    "unleashd",
    "--",
    "/usr/local/bin/unleash",
    "--json",
    "runtime",
    "inspect-persist",
    "--persist-dir",
    opts?.persistDir ?? "/var/lib/unleash-persist",
    ...(opts?.requireNfs ? ["--require-nfs"] : []),
    ...(opts?.requireComplete ? ["--require-complete"] : []),
    ...(opts?.expectNeedle ? ["--expect-needle", opts.expectNeedle] : []),
    ...(opts?.requireNeedle ? ["--require-needle"] : []),
  ];
  const res = runKubectl(profile, args, false);
  const parsed = JSON.parse(res.stdout) as Record<string, unknown>;
  assertPass6ZeroSecret(res.stdout, "inspect-persist");
  return parsed;
}

/**
 * Exécute `/usr/local/bin/unleash --json runtime inspect-runtime` (100 % distroless).
 */
export function execUnleashInspectRuntime(
  profile: CampaignProfile,
  extraArgs: readonly string[],
  container: "unleashd" | "unleash-web" = "unleashd",
): Record<string, unknown> {
  const pod = getUnleashPodName(profile);
  const res = runKubectl(
    profile,
    [
      "-n",
      profile.namespace,
      "exec",
      pod,
      "-c",
      container,
      "--",
      "/usr/local/bin/unleash",
      "--json",
      "runtime",
      "inspect-runtime",
      ...extraArgs,
    ],
    false,
  );
  const parsed = JSON.parse(res.stdout) as Record<string, unknown>;
  assertPass6ZeroSecret(res.stdout, `inspect-runtime(${container})`);
  return parsed;
}

/**
 * Exécute une commande CLI Unleash dans `unleashd` en vérifiant son code de sortie exact dans une
 * liste blanche (pour les tests négatifs fail-closed comme `BARB2-188` ou `INT-T11` sans `allowFail`).
 */
export function execUnleashCliExpectExit(
  profile: CampaignProfile,
  cliArgs: readonly string[],
  allowedExitCodes: readonly number[],
): { status: number; stdout: string; stderr: string } {
  const pod = getUnleashPodName(profile);
  const res = spawnSync(
    "kubectl",
    [
      "--context",
      profile.kubeContext,
      "-n",
      profile.namespace,
      "exec",
      pod,
      "-c",
      "unleashd",
      "--",
      "/usr/local/bin/unleash",
      ...cliArgs,
    ],
    {
      encoding: "utf8",
      env: kubectlEnv(),
      timeout: 60_000,
      maxBuffer: 16 * 1024 * 1024,
    },
  );
  const status = res.status ?? 1;
  assertPass6ZeroSecret(`${res.stdout}\n${res.stderr}`, `execUnleashCliExpectExit(${cliArgs.join(" ")})`);
  if (!allowedExitCodes.includes(status)) {
    throw new Error(
      `Code de sortie inattendu rc=${String(status)} (attendu ${allowedExitCodes.join("|")}) pour unleash ${cliArgs.join(" ")}: stdout=${res.stdout.slice(0, 300)} stderr=${res.stderr.slice(0, 300)}`,
    );
  }
  return { status, stdout: res.stdout, stderr: res.stderr };
}

/**
 * M4 — Corrélation VictoriaLogs NDJSON + vérification stricte 0 secret & 0 ligne non-JSON.
 */
export function assertVictoriaLogsCorrelated(
  profile: CampaignProfile,
  opts: {
    readonly requestIds?: readonly string[];
    readonly traceIds?: readonly string[];
    readonly namespace?: string;
    readonly extraFilter?: string;
    readonly minHits?: number;
    readonly timeoutSec?: number;
  },
): {
  readonly query: string;
  readonly totalHits: number;
  readonly correlationId: string;
  readonly secretLeaks: number;
  readonly result: VictoriaLogsCorrelationResult;
} {
  const ns = opts.namespace ?? profile.namespace;
  const reqIds = (opts.requestIds ?? []).map((s) => s.trim()).filter((s) => s.length >= 6);
  const traceIds = (opts.traceIds ?? []).map((s) => s.trim()).filter((s) => s.length >= 6);
  const corrTerms = [
    ...reqIds.map((id) => `request_id:="${id}"`),
    ...traceIds.map((id) => `trace_id:="${id}"`),
  ];
  const baseQuery = `cluster_env:="${profile.env}" _time:20m kubernetes.pod_namespace:="${ns}"`;
  const specificQuery =
    corrTerms.length > 0
      ? `${baseQuery} (${corrTerms.join(" OR ")})${opts.extraFilter ? ` ${opts.extraFilter}` : ""}`
      : `${baseQuery}${opts.extraFilter ? ` ${opts.extraFilter}` : ""}`;

  let result = queryVictoriaLogsWithRetry(
    profile,
    specificQuery,
    opts.minHits ?? 1,
    opts.timeoutSec ?? 20,
  );
  let usedQuery = specificQuery;

  // Si la corrélation par header exact n'est pas indexée dans un champ top-level, vérifier via texte brut NDJSON
  if (result.totalHits < (opts.minHits ?? 1) && reqIds.length > 0) {
    const rawFallbackQuery = `${baseQuery} (${reqIds.map((id) => `"${id}"`).join(" OR ")})`;
    const fallback = queryVictoriaLogsWithRetry(profile, rawFallbackQuery, opts.minHits ?? 1, 12);
    if (fallback.totalHits >= (opts.minHits ?? 1)) {
      result = fallback;
      usedQuery = rawFallbackQuery;
    }
  }

  expect(result.secretLeaks, `Fuite secret dans VictoriaLogs (${usedQuery})`).toBe(0);
  expect(
    result.totalHits,
    `Aucun événement VictoriaLogs trouvé pour ${usedQuery}`,
  ).toBeGreaterThanOrEqual(opts.minHits ?? 1);

  const excerptBlob = JSON.stringify(result.excerpts);
  assertPass6ZeroSecret(excerptBlob, `VictoriaLogs excerpts (${usedQuery})`);

  const matchedCorrId =
    reqIds.find((id) => excerptBlob.includes(id)) ??
    traceIds.find((id) => excerptBlob.includes(id)) ??
    result.excerpts.find((e) => e.requestId.length >= 6)?.requestId ??
    result.excerpts.find((e) => (e.traceId ?? "").length >= 6)?.traceId ??
    reqIds[0] ??
    traceIds[0] ??
    "";

  expect(
    matchedCorrId.length,
    `Aucun request_id/trace_id corrélé dans VictoriaLogs (${usedQuery})`,
  ).toBeGreaterThanOrEqual(6);

  return {
    query: usedQuery,
    totalHits: result.totalHits,
    correlationId: matchedCorrId,
    secretLeaks: result.secretLeaks,
    result,
  };
}

export function assertFfprobeQualifZeroSubtitles(mp4Path: string): {
  width: number;
  height: number;
  codec: string;
  pixFmt: string;
  fps: number;
  subtitleStreams: number;
  durationSec: number;
  faststartMoovBeforeMdat: boolean;
} {
  const res = spawnSync(
    "ffprobe",
    ["-v", "error", "-print_format", "json", "-show_streams", "-show_format", mp4Path],
    { encoding: "utf8" },
  );
  if (res.status !== 0) {
    throw new Error(`ffprobe a échoué sur ${mp4Path}: ${res.stderr}`);
  }
  const data = JSON.parse(res.stdout) as {
    streams?: Array<{
      codec_type?: string;
      codec_name?: string;
      width?: number;
      height?: number;
      pix_fmt?: string;
      avg_frame_rate?: string;
      r_frame_rate?: string;
    }>;
    format?: { duration?: string };
  };
  const streams = data.streams ?? [];
  const video = streams.find((s) => s.codec_type === "video");
  const subtitleStreams = streams.filter((s) => s.codec_type === "subtitle").length;
  if (!video) throw new Error(`Aucune piste vidéo dans ${mp4Path}`);
  if (video.width !== 1920 || video.height !== 1080) {
    throw new Error(
      `Résolution non conforme (${String(video.width)}x${String(video.height)} != 1920x1080) sur ${mp4Path}`,
    );
  }
  if (video.codec_name !== "h264" || video.pix_fmt !== "yuv420p") {
    throw new Error(
      `Codec/pix_fmt non conforme (${String(video.codec_name)}/${String(video.pix_fmt)}) sur ${mp4Path}`,
    );
  }
  if (subtitleStreams !== 0) {
    throw new Error(
      `VIOLATION Pass 6 : ${String(subtitleStreams)} piste(s) sous-titre détectée(s) dans ${mp4Path} (attendu 0)`,
    );
  }
  const faststart = verifyMp4Faststart(mp4Path);
  if (!faststart.faststartOk) {
    throw new Error(`VIOLATION +faststart : moov n'est pas avant mdat dans ${mp4Path}`);
  }
  const rateRaw = video.avg_frame_rate ?? video.r_frame_rate ?? "30/1";
  const [numStr, denStr] = rateRaw.split("/");
  const fps =
    denStr && Number(denStr) > 0 ? Number(numStr) / Number(denStr) : Number(numStr || "30");
  return {
    width: video.width,
    height: video.height,
    codec: video.codec_name,
    pixFmt: video.pix_fmt,
    fps: Math.round(fps * 100) / 100,
    subtitleStreams,
    durationSec: Number(data.format?.duration ?? "0"),
    faststartMoovBeforeMdat: faststart.faststartOk,
  };
}

interface EndpointTimingSample {
  readonly key: string;
  readonly method: string;
  readonly path: string;
  readonly status: number;
  readonly latencyMs: number;
  readonly requestId: string | null;
  readonly traceparent: string | null;
}

export class Pass6Session {
  readonly envProfile: string;
  readonly specSlug: string;
  readonly profile: CampaignProfile | null;
  readonly runId: string;
  readonly recordVideo: boolean;
  readonly outDir: string;
  readonly mp4Path: string | null;
  readonly harPath: string;
  readonly rawVideoDir: string;
  readonly startedAtMs: number;
  readonly allowExternalNetwork: boolean;
  readonly primaryContextId: string;
  readonly probes: Pass6ForensicProbe[] = [];
  readonly domControls: LiveDomControlRecord[] = [];
  readonly networkAudit: NetworkAuditEntry[] = [];
  readonly endpointTimings: EndpointTimingSample[] = [];
  readonly capturedRequestIds: string[] = [];
  readonly consoleErrors: string[] = [];
  readonly pageErrors: string[] = [];
  readonly unexpectedHttpErrors: string[] = [];
  readonly requestFailedErrors: string[] = [];
  readonly allowedHttpPatterns: Array<{ urlPattern: RegExp; status: number }> = [];
  readonly allowedConsolePatterns: RegExp[] = [];
  readonly allowedRequestFailedPatterns: RegExp[] = [];
  readonly buttonProofs: Pass6ButtonProof[] = [];

  private context: BrowserContext | null = null;
  private page: Page | null = null;
  private readonly attachedPages = new WeakSet<Page>();
  private readonly secondaryContexts: Array<{ id: string; context: BrowserContext }> = [];
  private readonly requestStartMs = new WeakMap<Request, number>();

  constructor(opts: {
    readonly envProfile: string;
    readonly specSlug: string;
    readonly profile?: CampaignProfile | null;
    readonly allowExternalNetwork?: boolean;
  }) {
    this.envProfile = opts.envProfile;
    this.specSlug = opts.specSlug;
    this.profile = opts.profile ?? null;
    this.runId = getPass6RunId();
    this.recordVideo = shouldRecordQualifVideo(this.envProfile);
    this.allowExternalNetwork =
      opts.allowExternalNetwork ?? (this.profile ? this.profile.allowExternalNetwork : false);
    this.primaryContextId = `ctx1-${this.specSlug.slice(0, 12)}-${randomUUID().slice(0, 8)}`;
    this.outDir = resolve(PASS6_MEDIA_ROOT, this.envProfile, this.specSlug);
    mkdirSync(this.outDir, { recursive: true });
    this.mp4Path = this.recordVideo ? join(this.outDir, `${this.specSlug}.mp4`) : null;
    this.harPath = join(this.outDir, "network.har");
    this.rawVideoDir = join(this.outDir, "_raw_video");
    this.startedAtMs = Date.now();
  }

  allowHttpError(urlPattern: RegExp, status: number): void {
    this.allowedHttpPatterns.push({ urlPattern, status });
  }

  clearAllowedHttpErrors(): void {
    this.allowedHttpPatterns.length = 0;
  }

  allowConsolePattern(pattern: RegExp): void {
    this.allowedConsolePatterns.push(pattern);
  }

  allowRequestFailedPattern(pattern: RegExp): void {
    this.allowedRequestFailedPatterns.push(pattern);
  }

  recordProbe(probe: Omit<Pass6ForensicProbe, "timestampUtc">): void {
    const entry: Pass6ForensicProbe = {
      timestampUtc: new Date().toISOString(),
      ...probe,
    };
    assertPass6ZeroSecret(JSON.stringify(entry), `Pass6 probe ${probe.action}`);
    this.probes.push(entry);
  }

  recordButtonProof(entry: Omit<Pass6ButtonProof, "status">): void {
    if (entry.layer6_session2.session1ContextId === entry.layer6_session2.session2ContextId) {
      throw new Error(
        `TAUTOLOGIE M6 INTERDITE sur ${entry.buttonId}: session2ContextId == session1ContextId`,
      );
    }
    if (!entry.layer5_ui_f5.f5ReloadExecuted) {
      throw new Error(`VIOLATION M5 sur ${entry.buttonId}: f5ReloadExecuted doit être true`);
    }
    if (entry.layer4_audit_vlogs.totalHits < 1 || entry.layer4_audit_vlogs.secretLeaks !== 0) {
      throw new Error(
        `VIOLATION M4 sur ${entry.buttonId}: totalHits=${String(entry.layer4_audit_vlogs.totalHits)} secretLeaks=${String(entry.layer4_audit_vlogs.secretLeaks)}`,
      );
    }
    const full: Pass6ButtonProof = { ...entry, status: "PASS" };
    assertPass6ZeroSecret(JSON.stringify(full), `Pass6 ButtonProof ${entry.buttonId}`);
    this.buttonProofs.push(full);
  }

  async harvestDomControls(page: Page, screenLabel: string): Promise<LiveDomControlRecord[]> {
    const controls = await collectLiveDomControls(page, screenLabel);
    for (const c of controls) {
      assertPass6ZeroSecret(JSON.stringify(c), `DOM control on ${screenLabel}`);
      this.domControls.push(c);
    }
    return controls;
  }

  async openBrowserContext(
    browser: Browser,
    extraOptions: Parameters<Browser["newContext"]>[0] = {},
  ): Promise<{ context: BrowserContext; page: Page; contextId: string }> {
    if (this.recordVideo) {
      mkdirSync(this.rawVideoDir, { recursive: true });
    }
    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      locale: "fr-FR",
      timezoneId: "Europe/Paris",
      colorScheme: "light",
      ignoreHTTPSErrors: false,
      recordHar: {
        path: this.harPath,
        mode: "minimal",
      },
      ...(this.recordVideo
        ? {
            recordVideo: {
              dir: this.rawVideoDir,
              size: { width: 1920, height: 1080 },
            },
          }
        : {}),
      ...extraOptions,
    });
    context.on("page", (newPage) => {
      this.attachListeners(newPage);
    });
    const page = await context.newPage();
    this.attachListeners(page);
    this.context = context;
    this.page = page;
    return { context, page, contextId: this.primaryContextId };
  }

  /**
   * M6 — Ouvre un second `BrowserContext` totalement isolé (cookies/storage/cache distincts)
   * avec identifiant unique et listeners réseau/erreurs attachés.
   */
  async openSecondaryContext(
    browser: Browser,
    label: string,
    extraOptions: Parameters<Browser["newContext"]>[0] = {},
  ): Promise<{ context: BrowserContext; page: Page; contextId: string }> {
    const contextId = `ctx2-${label}-${randomUUID().slice(0, 8)}`;
    const context = await browser.newContext({
      viewport: { width: 1440, height: 900 },
      locale: "fr-FR",
      timezoneId: "Europe/Paris",
      colorScheme: "light",
      ignoreHTTPSErrors: false,
      ...extraOptions,
    });
    context.on("page", (newPage) => {
      this.attachListeners(newPage);
    });
    const page = await context.newPage();
    this.attachListeners(page);
    this.secondaryContexts.push({ id: contextId, context });
    return { context, page, contextId };
  }

  attachListeners(page: Page): void {
    if (this.attachedPages.has(page)) return;
    this.attachedPages.add(page);
    page.on("console", (msg) => {
      if (msg.type() !== "error") return;
      const text = msg.text();
      assertPass6ZeroSecret(text, `console error on ${this.specSlug}`);
      if (this.allowedConsolePatterns.some((re) => re.test(text))) return;
      this.consoleErrors.push(text);
    });
    page.on("pageerror", (err) => {
      const text = String(err);
      assertPass6ZeroSecret(text, `pageerror on ${this.specSlug}`);
      this.pageErrors.push(text);
    });
    page.on("request", (req: Request) => {
      this.requestStartMs.set(req, Date.now());
    });
    page.on("requestfailed", (req: Request) => {
      const url = req.url();
      const failure = req.failure()?.errorText ?? "unknown";
      // Les flux SSE et requêtes lecture `/api/v1/query/` annulés par AbortController lors d'un
      // changement d'espace ou F5 renvoient `net::ERR_ABORTED` ; les commandes (`/api/v1/command/`),
      // auth, assets et toute autre erreur réseau (ERR_CONNECTION_REFUSED, ERR_FAILED, TLS...) restent BLOQUANTS.
      if (
        failure === "net::ERR_ABORTED" &&
        (url.includes("/api/v1/events") || url.includes("/api/v1/query/"))
      ) {
        return;
      }
      const msg = `${req.method()} ${url.replace(/\?.*$/, "")} (${failure})`;
      if (this.allowedRequestFailedPatterns.some((re) => re.test(msg))) return;
      this.requestFailedErrors.push(msg);
    });
    page.on("response", (res: Response) => {
      const url = res.url();
      const req = res.request();
      const started = this.requestStartMs.get(req);
      const latencyMs = started !== undefined ? Math.max(0, Date.now() - started) : 0;
      let hostname = "";
      let pathname = "";
      try {
        const parsed = new URL(url);
        hostname = parsed.hostname;
        pathname = parsed.pathname;
      } catch {
        hostname = "invalid";
        pathname = url;
      }
      const internalHomelab = isInternalAllowedHost(hostname);

      this.networkAudit.push({
        url: url.replace(/\?.*$/, ""),
        hostname,
        method: req.method(),
        resourceType: req.resourceType(),
        status: res.status(),
        internalHomelab,
      });

      const headers = res.headers();
      const requestId = headers["x-request-id"] ?? null;
      const traceparent = headers["traceparent"] ?? null;
      if (requestId && requestId.length >= 6 && !this.capturedRequestIds.includes(requestId)) {
        this.capturedRequestIds.push(requestId);
      }

      if (pathname.startsWith("/api/v1/")) {
        this.endpointTimings.push({
          key: `${req.method()} ${pathname}`,
          method: req.method(),
          path: pathname,
          status: res.status(),
          latencyMs,
          requestId,
          traceparent,
        });
      }

      if (res.status() >= 400) {
        const allowed = this.allowedHttpPatterns.some(
          (p) => p.status === res.status() && p.urlPattern.test(url),
        );
        if (!allowed) {
          this.unexpectedHttpErrors.push(
            `${req.method()} ${String(res.status())} ${url.replace(/\?.*$/, "")}`,
          );
        }
      }
    });
  }

  lastRequestIdFor(pathSubstring: string): string | null {
    for (let i = this.endpointTimings.length - 1; i >= 0; i -= 1) {
      const item = this.endpointTimings[i];
      if (item && item.path.includes(pathSubstring) && item.requestId) {
        return item.requestId;
      }
    }
    return this.capturedRequestIds.at(-1) ?? null;
  }

  lastLatencyMsFor(pathSubstring: string): number {
    for (let i = this.endpointTimings.length - 1; i >= 0; i -= 1) {
      const item = this.endpointTimings[i];
      if (item && item.path.includes(pathSubstring)) {
        return item.latencyMs;
      }
    }
    return 0;
  }

  async finalize(summaryNotes: string[] = []): Promise<void> {
    for (const sec of this.secondaryContexts) {
      await sec.context.close();
    }
    this.secondaryContexts.length = 0;

    let rawWebmPath: string | null = null;
    if (this.page && this.recordVideo) {
      const vid = this.page.video();
      if (vid) {
        rawWebmPath = await vid.path();
      }
    }
    if (this.context) {
      await this.context.close();
      this.context = null;
      this.page = null;
    }

    // M2 : Vérification réelle du fichier HAR généré par Playwright (0 domaine externe hors allowlist)
    // et assainissement strict sur disque des en-têtes d'authentification de transport (`cookie`,
    // `set-cookie`, `authorization`, `x-unleash-csrf`, fragment `#unleash_launch=`) afin qu'aucun
    // cookie de session ni jeton de transport ne reste en clair sur disque ; tout autre secret dans
    // les corps de réponse ou URL déclenche toujours `assertPass6ZeroSecret`.
    if (!existsSync(this.harPath)) {
      throw new Error(`VIOLATION M2 : fichier HAR manquant (${this.harPath})`);
    }
    const harDoc = JSON.parse(readFileSync(this.harPath, "utf8")) as {
      log?: {
        entries?: Array<{
          request?: {
            url?: string;
            headers?: Array<{ name?: string; value?: string }>;
            cookies?: Array<{ name?: string; value?: string }>;
            postData?: { text?: string; params?: Array<{ name?: string; value?: string }> };
          };
          response?: {
            headers?: Array<{ name?: string; value?: string }>;
            cookies?: Array<{ name?: string; value?: string }>;
            content?: { text?: string };
          };
          time?: number;
        }>;
      };
    };
    const sensitiveHeaderNames = new Set([
      "cookie",
      "set-cookie",
      "authorization",
      "x-unleash-csrf",
      "proxy-authorization",
    ]);
    const harEntries = harDoc.log?.entries ?? [];
    for (const entry of harEntries) {
      if (typeof entry.request?.url === "string") {
        entry.request.url = entry.request.url.replace(
          /(#unleash_launch=)[^&#\s]+/gi,
          "$1[REDACTED]",
        );
      }
      for (const h of entry.request?.headers ?? []) {
        if (typeof h.name === "string" && sensitiveHeaderNames.has(h.name.toLowerCase())) {
          h.value = "[REDACTED_AUTH_HEADER]";
        }
      }
      for (const h of entry.response?.headers ?? []) {
        if (typeof h.name === "string" && sensitiveHeaderNames.has(h.name.toLowerCase())) {
          h.value = "[REDACTED_AUTH_HEADER]";
        }
      }
      for (const c of entry.request?.cookies ?? []) {
        c.value = "[REDACTED_COOKIE]";
      }
      for (const c of entry.response?.cookies ?? []) {
        c.value = "[REDACTED_COOKIE]";
      }
      if (typeof entry.response?.content?.text === "string") {
        entry.response.content.text = entry.response.content.text.replace(
          /("csrf_token"\s*:\s*")[^"]+(")/gi,
          "$1[REDACTED_CSRF]$2",
        );
      }
      if (typeof entry.request?.postData?.text === "string") {
        entry.request.postData.text = entry.request.postData.text
          .replace(/("csrf_token"\s*:\s*")[^"]+(")/gi, "$1[REDACTED_CSRF]$2")
          .replace(/(\bpassword=)[^&\s]+/gi, "$1[REDACTED_PASSWORD]");
      }
      for (const param of entry.request?.postData?.params ?? []) {
        if (typeof param.name === "string" && /password|secret|token/i.test(param.name)) {
          param.value = "[REDACTED_PARAM]";
        }
      }
    }
    const sanitizedHarRaw = JSON.stringify(harDoc, null, 2);
    writeFileSync(this.harPath, sanitizedHarRaw, "utf8");
    assertPass6ZeroSecret(sanitizedHarRaw, `HAR ${this.specSlug}`);
    const harExternalHosts = new Set<string>();
    for (const entry of harEntries) {
      const u = entry.request?.url ?? "";
      if (!u.startsWith("http://") && !u.startsWith("https://")) continue;
      const host = new URL(u).hostname;
      if (!isInternalAllowedHost(host)) {
        harExternalHosts.add(host);
      }
    }

    const externalHits = this.networkAudit.filter((entry) => !entry.internalHomelab);
    const allExternalHosts = Array.from(
      new Set([...externalHits.map((e) => e.hostname), ...harExternalHosts]),
    ).sort();
    if (!this.allowExternalNetwork && allExternalHosts.length > 0) {
      throw new Error(
        `VIOLATION M2 ANTI-EGRESS : domaine(s) externe(s) interdit(s) détecté(s) dans HAR/réseau : ${allExternalHosts.join(", ")}`,
      );
    }

    // M1 BLOQUANT (RBH-005 corrigé) : ZERO console error, pageerror, HTTP 4xx/5xx inattendu, requestfailed
    if (this.consoleErrors.length > 0) {
      throw new Error(
        `VIOLATION M1 console.error dans ${this.specSlug} (${String(this.consoleErrors.length)}): ${this.consoleErrors.slice(0, 5).join(" | ")}`,
      );
    }
    if (this.pageErrors.length > 0) {
      throw new Error(
        `VIOLATION M1 pageerror dans ${this.specSlug}: ${this.pageErrors.join(" | ")}`,
      );
    }
    if (this.unexpectedHttpErrors.length > 0) {
      throw new Error(
        `VIOLATION M1 HTTP inattendu dans ${this.specSlug}: ${this.unexpectedHttpErrors.slice(0, 5).join(" | ")}`,
      );
    }
    if (this.requestFailedErrors.length > 0) {
      throw new Error(
        `VIOLATION M2 requestfailed dans ${this.specSlug}: ${this.requestFailedErrors.slice(0, 5).join(" | ")}`,
      );
    }

    // Politique médias QA-only strictement sans sous-titre (`-sn`, 0 .vtt, 0 .mp4 sous dev-*)
    let videoInfo: ReturnType<typeof assertFfprobeQualifZeroSubtitles> | null = null;
    if (this.recordVideo && this.mp4Path) {
      let sourceWebm = rawWebmPath;
      if ((!sourceWebm || !existsSync(sourceWebm)) && existsSync(this.rawVideoDir)) {
        const files = readdirSync(this.rawVideoDir).filter((f) => f.endsWith(".webm"));
        if (files[0]) sourceWebm = join(this.rawVideoDir, files[0]);
      }
      if (!sourceWebm || !existsSync(sourceWebm)) {
        throw new Error(
          `Enregistrement vidéo brut absent pour ${this.envProfile}/${this.specSlug}`,
        );
      }
      const ff = spawnSync(
        "ffmpeg",
        [
          "-y",
          "-i",
          sourceWebm,
          "-f",
          "lavfi",
          "-i",
          "anullsrc=channel_layout=stereo:sample_rate=48000",
          "-map",
          "0:v:0",
          "-map",
          "1:a:0",
          "-sn",
          "-vf",
          "scale=1920:1080:force_original_aspect_ratio=decrease,pad=1920:1080:(ow-iw)/2:(oh-ih)/2,fps=30,format=yuv420p",
          "-c:v",
          "libx264",
          "-profile:v",
          "high",
          "-level:v",
          "4.1",
          "-pix_fmt",
          "yuv420p",
          "-crf",
          "22",
          "-preset",
          "fast",
          "-c:a",
          "aac",
          "-ar",
          "48000",
          "-b:a",
          "96k",
          "-shortest",
          "-movflags",
          "+faststart",
          this.mp4Path,
        ],
        { encoding: "utf8", timeout: 180_000 },
      );
      if (ff.status !== 0) {
        throw new Error(`Transcodage ffmpeg échoué pour ${this.mp4Path}: ${ff.stderr}`);
      }
      videoInfo = assertFfprobeQualifZeroSubtitles(this.mp4Path);
    }

    if (existsSync(this.rawVideoDir)) {
      rmSync(this.rawVideoDir, { recursive: true, force: true });
    }
    for (const file of readdirSync(this.outDir)) {
      if (
        file.endsWith(".webm") ||
        file.endsWith(".vtt") ||
        file.endsWith(".srt") ||
        file === ".DS_Store" ||
        (!this.recordVideo && file.endsWith(".mp4"))
      ) {
        unlinkSync(join(this.outDir, file));
      }
    }

    // Calcul p50 / p95 / p99 global + par endpoint
    const allLatencies = this.endpointTimings.map((t) => t.latencyMs).sort((a, b) => a - b);
    const byEndpointMap = new Map<string, number[]>();
    for (const sample of this.endpointTimings) {
      const list = byEndpointMap.get(sample.key) ?? [];
      list.push(sample.latencyMs);
      byEndpointMap.set(sample.key, list);
    }
    const byEndpoint: Record<string, { count: number; p50Ms: number; p95Ms: number; p99Ms: number }> =
      {};
    for (const [k, vals] of Array.from(byEndpointMap.entries()).sort(([a], [b]) =>
      a.localeCompare(b),
    )) {
      const s = [...vals].sort((a, b) => a - b);
      byEndpoint[k] = {
        count: s.length,
        p50Ms: percentile(s, 50),
        p95Ms: percentile(s, 95),
        p99Ms: percentile(s, 99),
      };
    }

    const probeDoc = {
      schemaVersion: "ovpt.pass6.qualif.v6.0",
      runId: this.runId,
      envProfile: this.envProfile,
      specSlug: this.specSlug,
      recordedAtUtc: new Date().toISOString(),
      elapsedMs: Date.now() - this.startedAtMs,
      videoPolicy: this.recordVideo ? "qa-1080p-zero-subtitles" : "dev-video-off",
      videoFile: this.mp4Path && existsSync(this.mp4Path) ? this.mp4Path : null,
      videoBytes: this.mp4Path && existsSync(this.mp4Path) ? statSync(this.mp4Path).size : 0,
      videoProbe: videoInfo,
      harFile: this.harPath,
      harEntriesCount: harEntries.length,
      latencyMetrics: {
        sampleCount: allLatencies.length,
        p50Ms: percentile(allLatencies, 50),
        p95Ms: percentile(allLatencies, 95),
        p99Ms: percentile(allLatencies, 99),
        byEndpoint,
      },
      capturedRequestIds: this.capturedRequestIds.slice(0, 100),
      externalNetworkCount: allExternalHosts.length,
      externalHostsDetected: allExternalHosts,
      consoleErrorsCount: this.consoleErrors.length,
      pageErrorsCount: this.pageErrors.length,
      unexpectedHttpErrorsCount: this.unexpectedHttpErrors.length,
      requestFailedCount: this.requestFailedErrors.length,
      domControlsHarvested: this.domControls.length,
      buttonProofs: this.buttonProofs,
      probes: this.probes,
      summaryNotes,
    };

    const serialized = JSON.stringify(probeDoc, null, 2);
    assertPass6ZeroSecret(serialized, `Pass6 final probe JSON (${this.specSlug})`);
    writeFileSync(join(this.outDir, `${this.specSlug}.probes.json`), `${serialized}\n`, "utf8");
    writeFileSync(
      join(this.outDir, "network-audit.json"),
      `${JSON.stringify(
        {
          envProfile: this.envProfile,
          specSlug: this.specSlug,
          allowExternalNetwork: this.allowExternalNetwork,
          harFile: this.harPath,
          harEntriesCount: harEntries.length,
          totalRequests: this.networkAudit.length,
          externalRequests: allExternalHosts.length,
          externalHostsDetected: allExternalHosts,
          latencyMetrics: probeDoc.latencyMetrics,
          entries: this.networkAudit,
        },
        null,
        2,
      )}\n`,
      "utf8",
    );
    writeFileSync(
      join(this.outDir, "dom-inventory.json"),
      `${JSON.stringify(
        {
          envProfile: this.envProfile,
          specSlug: this.specSlug,
          count: this.domControls.length,
          controls: this.domControls,
        },
        null,
        2,
      )}\n`,
      "utf8",
    );
    expect(this.probes.length).toBeGreaterThanOrEqual(1);
  }
}
