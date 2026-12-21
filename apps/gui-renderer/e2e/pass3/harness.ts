// SPDX-License-Identifier: Apache-2.0
/**
 * Harnais atomique Pass 3 Exhaustif — Mandat Actif 160 (« Zéro Angle Mort : 1 Bouton / 1 Action /
 * 1 Provider / 1 Parcours = 1 Spec + 1 Vidéo 1080p »).
 *
 * Sortie exclusive :
 *   /Volumes/Home/MacStudioData/demo/unleash/pass3-exhaustive/<env-profil>/<ecran>/<action>.mp4
 *   + _meta/<action>/{thumbnail.png, chapters.txt, network-audit.json, probe.json, dom-inventory.json, steps/*.png}
 *
 * Invariants :
 * - 100 % clics réels, 0 mock, 0 page.route, 0 test.skip, 0 import caché.
 * - Zéro secret dans DOM, logs, probes, argv ou vidéos (`assertNoSecretLeak`).
 * - Garde stricte OpenRouter `:free` uniquement (`assertOpenRouterFreeModel`).
 * - Vidéo Full HD 1920x1080 h264 High yuv420p 30 fps AAC 48 kHz +faststart vérifiée ffprobe, 0 .webm.
 */

import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:net";
import { join, resolve } from "node:path";
import {
  expect,
  type Browser,
  type BrowserContext,
  type Page,
  type Response,
} from "@playwright/test";
import {
  assertNoSecretLeak,
  execUnleashOpQuery,
  getUnleashPodName,
  humanPause,
  injectCinemaCursorAndHalo,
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
  waitForPodRestartAndReady,
  waitUnleashConnected,
  type CampaignProfile,
  type FiveLayerProbe,
  type NetworkAuditEntry,
  type VictoriaLogsCorrelationResult,
} from "../m132/harness";

export {
  assertNoSecretLeak,
  execUnleashOpQuery,
  getUnleashPodName,
  humanPause,
  injectCinemaCursorAndHalo,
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
  waitForPodRestartAndReady,
  waitUnleashConnected,
  type CampaignProfile,
  type FiveLayerProbe,
  type NetworkAuditEntry,
  type VictoriaLogsCorrelationResult,
};

export const PASS3_MEDIA_ROOT =
  process.env.OVPT_PASS4_MEDIA_ROOT?.trim() ||
  process.env.OVPT_PASS3_MEDIA_ROOT?.trim() ||
  "/Volumes/Home/MacStudioData/demo/unleash/pass3-exhaustive";

export const ALLOWED_PAID_MODELS = new Set(["gpt-6-luna", "claude-haiku-5-5"]);

export function getPass3RunId(): string {
  const fromEnv = process.env.OVPT_RUN_ID?.trim();
  if (fromEnv && fromEnv.length > 0) return fromEnv;
  const stamp = new Date()
    .toISOString()
    .replace(/[-:TZ.]/g, "")
    .slice(0, 12);
  return `p3-unleash-${stamp}`;
}

export function assertOpenRouterFreeModel(model: string): string {
  const cleaned = model.trim();
  if (!cleaned || !cleaned.endsWith(":free")) {
    throw new Error(
      `INTERDICTION ABSOLUE OPENROUTER : modèle payant refusé fail-closed (« ${cleaned} »). Seuls les modèles « *:free » sont autorisés.`,
    );
  }
  return cleaned;
}

export function getOpenRouterFreeCandidates(): string[] {
  const secrets = loadLocalDevEnvSecrets();
  if ((secrets.OPENROUTER_FREE_ONLY ?? "true").trim().toLowerCase() !== "true") {
    throw new Error("OPENROUTER_FREE_ONLY doit valoir true");
  }
  const primary =
    secrets.OPENROUTER_MODEL ||
    secrets.UNLEASH_LIVE_TEST_OPENROUTER_MODEL ||
    "nvidia/nemotron-3.5-lightning:free";
  const fallbacks = (secrets.OPENROUTER_FALLBACK_FREE_MODELS ?? "")
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
  const all = Array.from(new Set([primary, ...fallbacks]));
  return all.map((m) => assertOpenRouterFreeModel(m));
}

export function assertAiGuardReady(profile: CampaignProfile): {
  namespace: string;
  runningReadyPods: number;
  totalPods: number;
} {
  const res = runKubectl(profile, ["-n", profile.aiGuardNamespace, "get", "pods", "-o", "json"]);
  const doc = JSON.parse(res.stdout) as {
    items?: Array<{
      metadata?: { name?: string; labels?: Record<string, string> };
      status?: { phase?: string; containerStatuses?: Array<{ ready?: boolean }> };
    }>;
  };
  const corePods = (doc.items ?? []).filter(
    (p) => !(p.metadata?.name ?? "").startsWith("aig-pw-ws-"),
  );
  const readyPods = corePods.filter(
    (p) =>
      p.status?.phase === "Running" &&
      (p.status.containerStatuses ?? []).length > 0 &&
      (p.status.containerStatuses ?? []).every((c) => c.ready === true),
  );
  if (corePods.length === 0 || readyPods.length !== corePods.length) {
    throw new Error(
      `AI-Guard non 100 % Running Ready dans ${profile.kubeContext}/${profile.aiGuardNamespace} (${String(readyPods.length)}/${String(corePods.length)})`,
    );
  }
  return {
    namespace: profile.aiGuardNamespace,
    runningReadyPods: readyPods.length,
    totalPods: corePods.length,
  };
}

export interface LiveDomControlRecord {
  readonly screen: string;
  readonly tag: string;
  readonly role: string;
  readonly testId: string | null;
  readonly id: string | null;
  readonly ariaLabel: string | null;
  readonly text: string;
  readonly disabled: boolean;
}

export async function collectLiveDomControls(
  page: Page,
  screen: string,
): Promise<LiveDomControlRecord[]> {
  return page.evaluate((screenName) => {
    const selector =
      'button, [role="tab"], [role="menuitem"], [role="combobox"], a[href], summary, input:not([type="hidden"]), select, textarea, [data-testid]';
    const els = Array.from(document.querySelectorAll<HTMLElement>(selector));
    const seen = new Set<string>();
    const out: LiveDomControlRecord[] = [];
    for (const el of els) {
      const style = window.getComputedStyle(el);
      const rect = el.getBoundingClientRect();
      if (
        style.display === "none" ||
        style.visibility === "hidden" ||
        rect.width === 0 ||
        rect.height === 0
      ) {
        continue;
      }
      const tag = el.tagName.toLowerCase();
      const role = el.getAttribute("role") ?? tag;
      const testId = el.getAttribute("data-testid");
      const id = el.id || null;
      const ariaLabel = el.getAttribute("aria-label");
      const text = el.textContent.replace(/\s+/g, " ").trim().slice(0, 80);
      const key = `${tag}|${role}|${testId ?? ""}|${id ?? ""}|${ariaLabel ?? ""}|${text}`;
      if (seen.has(key)) continue;
      seen.add(key);
      const disabled = el.hasAttribute("disabled") || el.getAttribute("aria-disabled") === "true";
      out.push({
        screen: screenName,
        tag,
        role,
        testId,
        id,
        ariaLabel,
        text,
        disabled,
      });
    }
    return out;
  }, screen);
}

export class Pass3AtomicSession {
  readonly envProfile: string;
  readonly screenSlug: string;
  readonly actionSlug: string;
  readonly profile: CampaignProfile | null;
  readonly runId: string;
  readonly mp4Path: string;
  readonly metaDir: string;
  readonly stepsDir: string;
  readonly rawVideoDir: string;
  readonly startedAtMs: number;
  readonly minDurationMs: number;
  readonly allowExternalNetwork: boolean;
  readonly chapters: Array<{ elapsedSec: number; title: string }> = [];
  readonly probes: FiveLayerProbe[] = [];
  readonly domControls: LiveDomControlRecord[] = [];
  readonly networkAudit: NetworkAuditEntry[] = [];
  readonly consoleErrors: string[] = [];
  readonly pageErrors: string[] = [];
  readonly unexpectedHttpErrors: string[] = [];
  readonly allowedHttpPatterns: Array<{ urlPattern: RegExp; status: number }> = [];
  readonly allowedConsolePatterns: RegExp[] = [];
  readonly apiResponses: Array<{
    url: string;
    method: string;
    status: number;
    requestId: string | null;
    timestampUtc: string;
  }> = [];

  private context: BrowserContext | null = null;
  private page: Page | null = null;
  private stepCounter = 0;
  private thumbnailPath: string | null = null;

  constructor(opts: {
    readonly envProfile: string;
    readonly screenSlug: string;
    readonly actionSlug: string;
    readonly profile?: CampaignProfile | null;
    readonly allowExternalNetwork?: boolean;
    readonly minDurationMs?: number;
  }) {
    this.envProfile = opts.envProfile;
    this.screenSlug = opts.screenSlug;
    this.actionSlug = opts.actionSlug;
    this.profile = opts.profile ?? null;
    this.runId = getPass3RunId();
    this.allowExternalNetwork =
      opts.allowExternalNetwork ?? opts.profile?.allowExternalNetwork ?? true;
    this.minDurationMs = opts.minDurationMs ?? 8_500;

    const screenDir = join(PASS3_MEDIA_ROOT, this.envProfile, this.screenSlug);
    this.mp4Path = join(screenDir, `${this.actionSlug}.mp4`);
    this.metaDir = join(screenDir, "_meta", this.actionSlug);
    this.stepsDir = join(this.metaDir, "steps");
    this.rawVideoDir = join(this.metaDir, "_raw_video");
    this.startedAtMs = Date.now();

    rmSync(this.metaDir, { recursive: true, force: true });
    if (existsSync(this.mp4Path)) unlinkSync(this.mp4Path);
    mkdirSync(this.stepsDir, { recursive: true });
    mkdirSync(this.rawVideoDir, { recursive: true });
    loadLocalDevEnvSecrets();
  }

  allowHttpError(urlPattern: RegExp, status: number): void {
    this.allowedHttpPatterns.push({ urlPattern, status });
  }

  allowConsoleError(pattern: RegExp): void {
    this.allowedConsolePatterns.push(pattern);
  }

  async openBrowserContext(
    browser: Browser,
    viewport: { width: number; height: number } = { width: 1920, height: 1080 },
  ): Promise<{ context: BrowserContext; page: Page }> {
    const context = await browser.newContext({
      viewport,
      recordVideo: {
        dir: this.rawVideoDir,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
      timezoneId: "Europe/Paris",
    });
    const page = await context.newPage();
    await injectCinemaCursorAndHalo(page);
    this.attachListeners(page);
    this.context = context;
    this.page = page;
    return { context, page };
  }

  attachListeners(page: Page): void {
    page.on("console", (msg) => {
      if (msg.type() === "error") {
        const text = msg.text();
        if (text.includes("Failed to load resource") && this.allowedHttpPatterns.length > 0) {
          return;
        }
        if (this.allowedConsolePatterns.some((re) => re.test(text))) {
          return;
        }
        this.consoleErrors.push(text);
      }
    });
    page.on("pageerror", (err) => {
      this.pageErrors.push(err.message);
    });
    page.on("request", (req) => {
      const url = req.url();
      if (!url.startsWith("http://") && !url.startsWith("https://")) return;
      try {
        const parsed = new URL(url);
        const host = parsed.hostname.toLowerCase();
        const internal =
          host.endsWith(".k8s.home.arpa") ||
          host === "localhost" ||
          host === "127.0.0.1" ||
          host === "::1";
        this.networkAudit.push({
          url: `${parsed.origin}${parsed.pathname}`,
          hostname: host,
          method: req.method(),
          resourceType: req.resourceType(),
          status: null,
          internalHomelab: internal,
        });
      } catch {
        // ignore unparseable URL
      }
    });
    page.on("response", (res: Response) => {
      const url = res.url();
      const status = res.status();
      const method = res.request().method();
      if (url.includes("/api/v1/")) {
        this.apiResponses.push({
          url: url.replace(/\?.*$/, ""),
          method,
          status,
          requestId: res.headers()["x-request-id"] ?? null,
          timestampUtc: new Date().toISOString(),
        });
      }
      if (status >= 400) {
        const allowed = this.allowedHttpPatterns.some(
          (p) => p.status === status && p.urlPattern.test(url),
        );
        if (!allowed) {
          this.unexpectedHttpErrors.push(`${String(status)} ${method} ${url.replace(/\?.*$/, "")}`);
        }
      }
    });
  }

  async captureStep(
    slug: string,
    chapterTitle: string,
    options?: { readonly isHeroThumbnail?: boolean; readonly targetPage?: Page },
  ): Promise<string> {
    const p = options?.targetPage ?? this.page;
    if (!p) throw new Error("Page non initialisée");
    this.stepCounter += 1;
    const num = String(this.stepCounter).padStart(2, "0");
    const cleanSlug = slug.replace(/^\d+-/, "");
    const outPath = join(this.stepsDir, `${num}-${cleanSlug}.png`);
    const elapsedSec = Math.max(0, Math.floor((Date.now() - this.startedAtMs) / 1000));
    this.chapters.push({ elapsedSec, title: chapterTitle });
    await p.screenshot({ path: outPath, fullPage: false });
    if (options?.isHeroThumbnail || this.thumbnailPath === null) {
      this.thumbnailPath = outPath;
    }
    const bodyText = await p.evaluate(() => document.body.innerText).catch(() => "");
    assertNoSecretLeak(bodyText, `DOM step ${num}-${slug}`);
    return outPath;
  }

  async harvestDomInventory(targetPage?: Page, label?: string): Promise<number> {
    const p = targetPage ?? this.page;
    if (!p) return 0;
    const rows = await collectLiveDomControls(p, label ?? this.screenSlug);
    this.domControls.push(...rows);
    return rows.length;
  }

  recordProbe(probe: Omit<FiveLayerProbe, "timestampUtc">): void {
    const entry: FiveLayerProbe = {
      ...probe,
      timestampUtc: new Date().toISOString(),
    };
    assertNoSecretLeak(JSON.stringify(entry), `probe ${probe.action}`);
    this.probes.push(entry);
  }

  async finalize(summaryNotes: readonly string[] = []): Promise<{
    mp4Path: string;
    durationSec: number;
    externalHostViolations: string[];
  }> {
    const elapsed = Date.now() - this.startedAtMs;
    if (elapsed < this.minDurationMs && this.page) {
      await this.page.waitForTimeout(this.minDurationMs - elapsed);
    }

    const videoHandle = this.page?.video() ?? null;
    if (this.context) {
      await this.context.close();
      this.context = null;
      this.page = null;
    }

    let rawWebmPath: string | null = null;
    if (videoHandle) {
      rawWebmPath = await videoHandle.path().catch(() => null);
    }
    if (!rawWebmPath || !existsSync(rawWebmPath)) {
      const files = readdirSync(this.rawVideoDir).filter((f) => f.endsWith(".webm"));
      if (files[0]) rawWebmPath = join(this.rawVideoDir, files[0]);
    }
    if (!rawWebmPath || !existsSync(rawWebmPath)) {
      throw new Error(
        `Aucun fichier vidéo .webm généré pour ${this.screenSlug}/${this.actionSlug}`,
      );
    }

    const ff = spawnSync(
      "ffmpeg",
      [
        "-y",
        "-i",
        rawWebmPath,
        "-f",
        "lavfi",
        "-i",
        "anullsrc=channel_layout=stereo:sample_rate=48000",
        "-map",
        "0:v:0",
        "-map",
        "1:a:0",
        "-shortest",
        "-c:v",
        "libx264",
        "-profile:v",
        "high",
        "-level",
        "4.2",
        "-pix_fmt",
        "yuv420p",
        "-r",
        "30",
        "-vf",
        "scale=1920:1080:force_original_aspect_ratio=decrease,pad=1920:1080:(ow-iw)/2:(oh-ih)/2:color=#161714",
        "-crf",
        "20",
        "-preset",
        "fast",
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        "-ar",
        "48000",
        "-movflags",
        "+faststart",
        this.mp4Path,
      ],
      { encoding: "utf8", timeout: 180_000 },
    );
    if (ff.status !== 0 || !existsSync(this.mp4Path)) {
      throw new Error(
        `ffmpeg transcode failed pour ${this.screenSlug}/${this.actionSlug}: ${ff.stderr}`,
      );
    }
    rmSync(this.rawVideoDir, { recursive: true, force: true });

    const probeRes = spawnSync(
      "ffprobe",
      ["-v", "error", "-print_format", "json", "-show_format", "-show_streams", this.mp4Path],
      { encoding: "utf8", timeout: 30_000 },
    );
    if (probeRes.status !== 0) {
      throw new Error(`ffprobe failed sur ${this.mp4Path}: ${probeRes.stderr}`);
    }
    const ffprobe = JSON.parse(probeRes.stdout) as {
      format?: { duration?: string; size?: string };
      streams?: Array<{
        codec_type?: string;
        codec_name?: string;
        width?: number;
        height?: number;
        pix_fmt?: string;
        r_frame_rate?: string;
      }>;
    };
    const vStream = ffprobe.streams?.find((s) => s.codec_type === "video");
    const aStream = ffprobe.streams?.find((s) => s.codec_type === "audio");
    const durationSec = Number(ffprobe.format?.duration ?? "0");
    if (
      !vStream ||
      vStream.codec_name !== "h264" ||
      vStream.width !== 1920 ||
      vStream.height !== 1080 ||
      vStream.pix_fmt !== "yuv420p" ||
      !aStream ||
      aStream.codec_name !== "aac" ||
      durationSec < 5
    ) {
      throw new Error(
        `Contrôle ffprobe non conforme pour ${this.mp4Path}: ${JSON.stringify({ vStream, aStream, durationSec })}`,
      );
    }

    const faststart = verifyMp4Faststart(this.mp4Path);
    if (!faststart.faststartOk) {
      throw new Error(
        `Contrôle faststart (moov < mdat) échoué pour ${this.mp4Path}: ${JSON.stringify(faststart)}`,
      );
    }

    const thumbDest = join(this.metaDir, "thumbnail.png");
    if (this.thumbnailPath && existsSync(this.thumbnailPath)) {
      copyFileSync(this.thumbnailPath, thumbDest);
    }

    const chaptersLines = this.chapters.map((c, idx) => {
      const sec = idx === 0 ? 0 : c.elapsedSec;
      const mm = String(Math.floor(sec / 60)).padStart(2, "0");
      const ss = String(sec % 60).padStart(2, "0");
      return `${mm}:${ss} ${c.title}`;
    });
    writeFileSync(join(this.metaDir, "chapters.txt"), `${chaptersLines.join("\n")}\n`, "utf8");

    const uniqueHosts = Array.from(new Set(this.networkAudit.map((n) => n.hostname))).sort();
    const externalHostViolations = this.allowExternalNetwork
      ? []
      : uniqueHosts.filter(
          (h) => !h.endsWith(".k8s.home.arpa") && h !== "localhost" && h !== "127.0.0.1",
        );

    const networkAuditJson = JSON.stringify(
      {
        envProfile: this.envProfile,
        screen: this.screenSlug,
        action: this.actionSlug,
        allowExternalNetwork: this.allowExternalNetwork,
        totalRequests: this.networkAudit.length,
        uniqueHosts,
        externalHostViolations,
      },
      null,
      2,
    );
    assertNoSecretLeak(networkAuditJson, `network-audit.json ${this.actionSlug}`);
    writeFileSync(join(this.metaDir, "network-audit.json"), `${networkAuditJson}\n`, "utf8");

    const domInvJson = JSON.stringify(
      {
        envProfile: this.envProfile,
        screen: this.screenSlug,
        action: this.actionSlug,
        controlsCount: this.domControls.length,
        controls: this.domControls,
      },
      null,
      2,
    );
    assertNoSecretLeak(domInvJson, `dom-inventory.json ${this.actionSlug}`);
    writeFileSync(join(this.metaDir, "dom-inventory.json"), `${domInvJson}\n`, "utf8");

    const traceJson = JSON.stringify(
      {
        envProfile: this.envProfile,
        screen: this.screenSlug,
        action: this.actionSlug,
        runId: this.runId,
        recordedAtUtc: new Date().toISOString(),
        video: {
          relativePath: `${this.envProfile}/${this.screenSlug}/${this.actionSlug}.mp4`,
          sizeBytes: statSync(this.mp4Path).size,
          durationSec,
          width: vStream.width,
          height: vStream.height,
          codec: vStream.codec_name,
          pixFmt: vStream.pix_fmt,
          fps: vStream.r_frame_rate ?? "30/1",
          audioCodec: aStream.codec_name,
          faststartMoovBeforeMdat: faststart.faststartOk,
          moovOffset: faststart.moovOffset,
          mdatOffset: faststart.mdatOffset,
        },
        consoleErrors: this.consoleErrors,
        pageErrors: this.pageErrors,
        unexpectedHttpErrors: this.unexpectedHttpErrors,
        externalHostViolations,
        apiResponseCount: this.apiResponses.length,
        sampleRequestIds: this.apiResponses
          .map((r) => r.requestId)
          .filter((x): x is string => Boolean(x))
          .slice(0, 20),
        probes: this.probes,
        notes: summaryNotes,
      },
      null,
      2,
    );
    assertNoSecretLeak(traceJson, `probe.json ${this.actionSlug}`);
    writeFileSync(join(this.metaDir, "probe.json"), `${traceJson}\n`, "utf8");

    expect(
      externalHostViolations,
      `AIRGAP VIOLATION: requêtes externes interdites détectées: ${externalHostViolations.join(", ")}`,
    ).toEqual([]);
    expect(this.pageErrors, `Erreurs JS non gérées: ${this.pageErrors.join(" | ")}`).toEqual([]);
    expect(this.consoleErrors, `Erreurs console: ${this.consoleErrors.join(" | ")}`).toEqual([]);
    expect(
      this.unexpectedHttpErrors,
      `Erreurs HTTP inattendues: ${this.unexpectedHttpErrors.join(" | ")}`,
    ).toEqual([]);

    return { mp4Path: this.mp4Path, durationSec, externalHostViolations };
  }
}

export interface LocalMacosUnleashInstance {
  readonly baseUrl: string;
  readonly launchToken: string;
  readonly dataDir: string;
  readonly socketPath: string;
  readonly keychainPath: string;
  readonly binsDir: string;
  readonly authorityGeneration: string;
  readonly storeSecretInEphemeralKeychain: (opaqueRef: string, secretVal: string) => void;
  readonly cleanup: () => Promise<void>;
}

async function allocateFreeLoopbackPort(): Promise<number> {
  return new Promise((resolvePort, rejectPort) => {
    const srv = createServer();
    srv.unref();
    srv.on("error", rejectPort);
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      if (!addr || typeof addr === "string") {
        srv.close(() => {
          rejectPort(new Error("Impossible d'allouer un port loopback"));
        });
        return;
      }
      const { port } = addr;
      srv.close((err) => {
        if (err) {
          rejectPort(err);
        } else {
          resolvePort(port);
        }
      });
    });
  });
}

export interface LocalMacosUnleashOptions {
  readonly extraDaemonArgs?: string[];
  readonly existingDataDir?: string;
  readonly keepDataDirOnCleanup?: boolean;
}

export async function startLocalMacosUnleashStack(
  options: LocalMacosUnleashOptions = {},
): Promise<LocalMacosUnleashInstance> {
  const binsDir =
    process.env.OVPT_LOCAL_UNLEASH_BINS_DIR?.trim() ||
    "/Volumes/Home/MacStudioData/Caches/unleash-cargo-target/debug";
  const distDir =
    process.env.OVPT_LOCAL_UNLEASH_DIST_DIR?.trim() ||
    "/Volumes/Home/MacStudioData/Caches/unleash-gui-renderer/dist";
  const daemonBin = join(binsDir, "unleashd");
  const cliBin = join(binsDir, "unleash");
  if (!existsSync(daemonBin) || !existsSync(cliBin)) {
    throw new Error(`Binaires natifs macOS introuvables dans ${binsDir}`);
  }
  if (!existsSync(join(distDir, "index.html"))) {
    throw new Error(`Assets GUI dist introuvables dans ${distDir}`);
  }

  const tag = randomBytes(4).toString("hex");
  const tmpRoot = `/tmp/unleash-p4-${tag}`;
  const dataDir = options.existingDataDir ?? join(tmpRoot, "data");
  const rdvDir = join(tmpRoot, "rdv");
  const kcPath = join(tmpRoot, `kc-${tag}.keychain-db`);
  const launchTokenFile = join(tmpRoot, "launch.token");
  mkdirSync(dataDir, { recursive: true, mode: 0o700 });
  mkdirSync(rdvDir, { recursive: true, mode: 0o700 });

  // Trousseau macOS isolé éphémère (0 écriture dans login.keychain-db, supprimé dans cleanup)
  const kcPw = randomBytes(24).toString("hex");
  const kcInit = spawnSync("/usr/bin/security", ["-i"], {
    input:
      `create-keychain -p "${kcPw}" "${kcPath}"\n` +
      `set-keychain-settings "${kcPath}"\n` +
      `unlock-keychain -p "${kcPw}" "${kcPath}"\n`,
    encoding: "utf8",
    timeout: 20_000,
  });
  if (kcInit.status !== 0 || !existsSync(kcPath)) {
    throw new Error(`Échec création trousseau macOS isolé: ${kcInit.stderr}`);
  }

  const storeSecretInEphemeralKeychain = (opaqueRef: string, secretVal: string): void => {
    const b64 = Buffer.from(secretVal, "utf8").toString("base64");
    const wrappedHex = Buffer.from(`ovpt-b64v1:${b64}`, "ascii").toString("hex");
    const tFlags = `-T "${resolve(daemonBin)}" -T "/usr/bin/security"`;
    const cmd = `add-generic-password -U -a ${opaqueRef} -s ovpt.unleash ${tFlags} -X ${wrappedHex} "${kcPath}"\n`;
    const res = spawnSync("/usr/bin/security", ["-i"], {
      input: cmd,
      encoding: "utf8",
      timeout: 15_000,
    });
    if (res.status !== 0) {
      throw new Error(`Échec écriture trousseau éphémère (${opaqueRef}): ${res.stderr}`);
    }
  };

  const port = await allocateFreeLoopbackPort();
  const baseUrl = `http://127.0.0.1:${String(port)}`;

  // Ne jamais transmettre de clé API brute dans l'environnement des processus Unleash (Zero-Secret)
  const sanitizedBaseEnv = Object.fromEntries(
    Object.entries(process.env).filter(
      ([k]) => !/(OPENAI|ANTHROPIC|OPENROUTER|GEMINI).*KEY/i.test(k),
    ),
  );
  const daemonEnv: NodeJS.ProcessEnv = {
    ...sanitizedBaseEnv,
    UNLEASH_MACOS_KEYCHAIN_PATH: kcPath,
    UNLEASH_LIVE_TESTS: "1",
    UNLEASH_LOG_FORMAT: "json",
    UNLEASH_LOG_SERVICE: "unleashd",
  };

  const daemonProc: ChildProcess = spawn(
    daemonBin,
    [
      "--data-root",
      dataDir,
      "--rendezvous-dir",
      rdvDir,
      "--foreground",
      "--ready-json",
      ...(options.extraDaemonArgs ?? []),
    ],
    { env: daemonEnv, stdio: ["ignore", "pipe", "pipe"] },
  );

  let daemonStderr = "";
  daemonProc.stderr?.on("data", (chunk: Buffer) => {
    daemonStderr += chunk.toString("utf8");
  });

  const { socketPath, authorityGeneration } = await new Promise<{
    socketPath: string;
    authorityGeneration: string;
  }>((resolveReady, rejectReady) => {
    const timer = setTimeout(() => {
      rejectReady(new Error(`Timeout attente --ready-json unleashd: ${daemonStderr}`));
    }, 25_000);
    let buf = "";
    daemonProc.stdout?.on("data", (chunk: Buffer) => {
      buf += chunk.toString("utf8");
      for (const line of buf.split(/\r?\n/)) {
        const trimmed = line.trim();
        if (trimmed.startsWith("{")) {
          try {
            const parsed = JSON.parse(trimmed) as {
              socket_path?: string;
              authority_generation?: string;
            };
            if (parsed.socket_path && parsed.authority_generation) {
              clearTimeout(timer);
              resolveReady({
                socketPath: parsed.socket_path,
                authorityGeneration: parsed.authority_generation,
              });
              return;
            }
          } catch {
            // wait more data
          }
        }
      }
    });
    daemonProc.on("exit", (code) => {
      clearTimeout(timer);
      rejectReady(new Error(`unleashd terminé prématurément (${String(code)}): ${daemonStderr}`));
    });
  });

  const webProc: ChildProcess = spawn(
    cliBin,
    [
      "web",
      "serve",
      "--socket",
      socketPath,
      "--listen",
      `127.0.0.1:${String(port)}`,
      "--auth-mode",
      "none",
      "--dist-dir",
      distDir,
      "--launch-token-file",
      launchTokenFile,
    ],
    { env: daemonEnv, stdio: ["ignore", "pipe", "pipe"] },
  );

  const deadline = Date.now() + 25_000;
  let launchToken = "";
  while (Date.now() < deadline) {
    if (existsSync(launchTokenFile)) {
      const txt = readFileSync(launchTokenFile, "utf8").trim();
      if (txt.length >= 16) {
        launchToken = txt;
        chmodSync(launchTokenFile, 0o600);
        break;
      }
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  if (!launchToken) {
    webProc.kill("SIGTERM");
    daemonProc.kill("SIGTERM");
    throw new Error("Jeton de lancement unleash-web loopback introuvable");
  }

  // Attendre /healthz == 200
  const healthDeadline = Date.now() + 20_000;
  let healthy = false;
  while (Date.now() < healthDeadline) {
    try {
      const r = await fetch(`${baseUrl}/healthz`);
      if (r.status === 200) {
        healthy = true;
        break;
      }
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 200));
  }
  if (!healthy) {
    webProc.kill("SIGTERM");
    daemonProc.kill("SIGTERM");
    throw new Error(`unleash-web non prêt sur ${baseUrl}`);
  }

  const cleanup = async (): Promise<void> => {
    webProc.kill("SIGTERM");
    daemonProc.kill("SIGTERM");
    await new Promise((r) => setTimeout(r, 800));
    webProc.kill("SIGKILL");
    daemonProc.kill("SIGKILL");
    spawnSync("/usr/bin/security", ["delete-keychain", kcPath], { stdio: "ignore" });
    if (!options.keepDataDirOnCleanup) {
      rmSync(tmpRoot, { recursive: true, force: true });
    }
  };

  return {
    baseUrl,
    launchToken,
    dataDir,
    socketPath,
    keychainPath: kcPath,
    binsDir,
    authorityGeneration,
    storeSecretInEphemeralKeychain,
    cleanup,
  };
}

export interface LocalWebSessionAuth {
  readonly csrf: string;
  readonly cookie: string;
}

export interface LocalSqliteProviderMetrics {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly provider_profiles_total: number;
  readonly distinct_profile_ids: number;
  readonly model_calls_total: number;
  readonly provider_probes_total: number;
  readonly provider_probes_failed: number;
  readonly replay_workers_active: number;
  readonly capacity_reservations_held: number;
  readonly active_principal_id: string;
}

export async function fetchLocalWebSession(
  inst: LocalMacosUnleashInstance,
): Promise<LocalWebSessionAuth> {
  const res = await fetch(`${inst.baseUrl}/api/v1/auth/status`, {
    headers: { Authorization: `Bearer ${inst.launchToken}` },
  });
  if (res.status !== 200) {
    throw new Error(`GET /api/v1/auth/status loopback a retourné HTTP ${String(res.status)}`);
  }
  const setCookies =
    typeof res.headers.getSetCookie === "function"
      ? res.headers.getSetCookie()
      : [res.headers.get("set-cookie") ?? ""].filter(Boolean);
  const cookie = setCookies
    .map((c) => c.split(";")[0] ?? "")
    .filter(Boolean)
    .join("; ");
  const data = (await res.json()) as { csrf_token?: string };
  if (!data.csrf_token) throw new Error("csrf_token absent dans /api/v1/auth/status loopback");
  return { csrf: data.csrf_token, cookie };
}

export async function localWebQuery(
  inst: LocalMacosUnleashInstance,
  auth: LocalWebSessionAuth,
  op: string,
  projectId: string | null,
  payload: Record<string, unknown>,
): Promise<Record<string, unknown>> {
  const res = await fetch(`${inst.baseUrl}/api/v1/query/${op}`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Unleash-CSRF": auth.csrf,
      Origin: inst.baseUrl,
      "Sec-Fetch-Site": "same-origin",
      Authorization: `Bearer ${inst.launchToken}`,
      ...(auth.cookie ? { Cookie: auth.cookie } : {}),
    },
    body: JSON.stringify({ project_id: projectId, payload }),
  });
  const text = await res.text();
  if (!res.ok) throw new Error(`Local query ${op} HTTP ${String(res.status)}: ${text}`);
  const parsed = JSON.parse(text) as { result?: Record<string, unknown> };
  return parsed.result ?? {};
}

export async function localWebCommand(
  inst: LocalMacosUnleashInstance,
  auth: LocalWebSessionAuth,
  op: string,
  args: {
    projectId: string | null;
    aggregateId?: string;
    expectedRevision?: number;
    payload: Record<string, unknown>;
  },
): Promise<{ status: number; body: Record<string, unknown>; raw: string }> {
  const res = await fetch(`${inst.baseUrl}/api/v1/command/${op}`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Unleash-CSRF": auth.csrf,
      Origin: inst.baseUrl,
      "Sec-Fetch-Site": "same-origin",
      Authorization: `Bearer ${inst.launchToken}`,
      ...(auth.cookie ? { Cookie: auth.cookie } : {}),
    },
    body: JSON.stringify({
      command_id: randomUUID(),
      project_id: args.projectId,
      aggregate_id: args.aggregateId ?? randomUUID(),
      expected_revision: args.expectedRevision ?? 0,
      payload: args.payload,
    }),
  });
  const raw = await res.text();
  let body: Record<string, unknown> = {};
  try {
    const parsed = JSON.parse(raw) as { receipt?: Record<string, unknown> } & Record<
      string,
      unknown
    >;
    body = parsed.receipt ?? parsed;
  } catch {
    // non-json
  }
  return { status: res.status, body, raw };
}

export function probeLocalSqliteProviders(dataDir: string): LocalSqliteProviderMetrics {
  const dbPath = join(dataDir, "unleash-authority.db");
  const script = `
import json, sqlite3, sys
conn = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
cur = conn.cursor()
uv = cur.execute("PRAGMA user_version").fetchone()[0]
integ = cur.execute("PRAGMA integrity_check").fetchone()[0]
profiles_total = cur.execute("SELECT COUNT(*) FROM provider_profiles").fetchone()[0]
distinct_pids = cur.execute("SELECT COUNT(DISTINCT profile_id) FROM provider_profiles").fetchone()[0]
model_calls = cur.execute("SELECT COUNT(*) FROM model_calls").fetchone()[0]
probes_total = cur.execute("SELECT COUNT(*) FROM provider_probes").fetchone()[0]
probes_failed = cur.execute("SELECT COUNT(*) FROM provider_probes WHERE state = 'failed'").fetchone()[0]
workers = cur.execute("SELECT COUNT(*) FROM replay_workers WHERE state NOT IN ('exited','stopped','completed','failed','terminated')").fetchone()[0]
resv = cur.execute("SELECT COUNT(*) FROM capacity_reservations WHERE state = 'held'").fetchone()[0]
p_row = cur.execute("SELECT principal_id FROM principals WHERE state = 'active' LIMIT 1").fetchone()
print(json.dumps({
    "user_version": uv,
    "integrity_ok": integ == "ok",
    "provider_profiles_total": profiles_total,
    "distinct_profile_ids": distinct_pids,
    "model_calls_total": model_calls,
    "provider_probes_total": probes_total,
    "provider_probes_failed": probes_failed,
    "replay_workers_active": workers,
    "capacity_reservations_held": resv,
    "active_principal_id": str(p_row[0]) if p_row else "",
}))
`;
  const out = spawnSync("python3", ["-c", script, dbPath], { encoding: "utf8", timeout: 15_000 });
  if (out.status !== 0) {
    throw new Error(`Sonde SQLite locale Pass 3 échouée : ${out.stderr}`);
  }
  return JSON.parse(out.stdout.trim()) as LocalSqliteProviderMetrics;
}

export async function bootstrapLocalProjectAndPolicy(
  inst: LocalMacosUnleashInstance,
  auth: LocalWebSessionAuth,
  projectName: string,
): Promise<{ projectId: string; principalId: string; policyRev: number }> {
  const projectId = randomUUID();
  const cProj = await localWebCommand(inst, auth, "CreateProject", {
    projectId,
    aggregateId: projectId,
    expectedRevision: 0,
    payload: { name: projectName, weight: 1 },
  });
  expect(cProj.status, cProj.raw).toBe(200);

  let policyRev = 0;
  const initPol = await localWebCommand(inst, auth, "SetPolicy", {
    projectId: null,
    aggregateId: inst.authorityGeneration,
    expectedRevision: policyRev,
    payload: {
      scope_kind: "global",
      scope_id: "global",
      isolation_mode: "standard",
      policy_version: "pass3-init",
      reason: "Politique initiale Pass 3 (0 profil pré-semé)",
    },
  });
  expect(initPol.status, initPol.raw).toBe(200);
  policyRev += 1;

  const userSettings = await localWebQuery(inst, auth, "ReadSettings", null, {
    scope_kind: "user",
    scope_id: "default",
  });
  const userSettingsRev = typeof userSettings.revision === "number" ? userSettings.revision : 0;
  const setBudget = await localWebCommand(inst, auth, "SetSettings", {
    projectId: null,
    aggregateId: inst.authorityGeneration,
    expectedRevision: userSettingsRev,
    payload: {
      scope_kind: "user",
      scope_id: "default",
      patch: {
        budget_account: {
          scope_type: "global",
          scope_id: "global",
          currency: "USD",
          limit_micros: 5_000_000,
        },
      },
    },
  });
  expect(setBudget.status, setBudget.raw).toBe(200);

  const projSettings = await localWebQuery(inst, auth, "ReadSettings", projectId, {
    scope_kind: "project",
    scope_id: projectId,
  });
  const projSettingsRev = typeof projSettings.revision === "number" ? projSettings.revision : 0;
  const setProjBudget = await localWebCommand(inst, auth, "SetSettings", {
    projectId,
    aggregateId: projectId,
    expectedRevision: projSettingsRev,
    payload: {
      scope_kind: "project",
      scope_id: projectId,
      patch: {
        budget_account: {
          scope_type: "project",
          scope_id: projectId,
          currency: "USD",
          limit_micros: 5_000_000,
        },
      },
    },
  });
  expect(setProjBudget.status, setProjBudget.raw).toBe(200);

  const initSql = probeLocalSqliteProviders(inst.dataDir);
  expect(initSql.integrity_ok).toBe(true);
  expect(initSql.provider_profiles_total).toBe(0);
  expect(initSql.active_principal_id).toBeTruthy();

  return { projectId, principalId: initSql.active_principal_id, policyRev };
}

export async function provisionLocalSecretKey(
  inst: LocalMacosUnleashInstance,
  auth: LocalWebSessionAuth,
  profileId: string,
  secretVal: string,
  providerLabel: string,
): Promise<string> {
  const secretRefId = randomUUID();
  const begin = await localWebCommand(inst, auth, "BeginSecretImport", {
    projectId: null,
    aggregateId: secretRefId,
    expectedRevision: 0,
    payload: {
      client_kind: "cli",
      namespace: "provider",
      purpose: "api_key",
      secret_kind: "api_key",
      scope_kind: "user",
      scope_id: "default",
      target_kind: "provider_profile",
      target_id: profileId,
    },
  });
  expect(begin.status, begin.raw).toBe(200);
  const opaqueRef =
    typeof begin.body.result_ref === "string" && begin.body.result_ref.startsWith("os-secret:")
      ? begin.body.result_ref
      : `os-secret:unleash/pass3/${secretRefId}`;

  inst.storeSecretInEphemeralKeychain(opaqueRef, secretVal);

  const setRef = await localWebCommand(inst, auth, "SetSecretReference", {
    projectId: null,
    aggregateId: secretRefId,
    expectedRevision: 0,
    payload: {
      secret_ref_id: secretRefId,
      opaque_secret_ref: opaqueRef,
      target_kind: "provider_profile",
      target_id: profileId,
      scope_kind: "user",
      scope_id: "default",
      reason: `Provisionnement hôte Zero-Secret Pass 3 (${providerLabel})`,
    },
  });
  expect(setRef.status, setRef.raw).toBe(200);
  return opaqueRef;
}

export async function runLocalProviderProbes(
  inst: LocalMacosUnleashInstance,
  auth: LocalWebSessionAuth,
  opts: {
    principalId: string;
    policyRev: number;
    profileId: string;
    locality: "approved_remote" | "local_only";
    phases: readonly ("connect" | "inventory" | "generation_probe")[];
    connectTimeoutMs?: number;
  },
): Promise<{ policyRev: number; results: Record<string, { status: number; raw: string }> }> {
  let policyRev = opts.policyRev;
  const results: Record<string, { status: number; raw: string }> = {};

  const detail = await localWebQuery(inst, auth, "GetProviderProfile", null, {
    profile_id: opts.profileId,
    profile_version: 1,
  });
  const cfgReceipt =
    typeof detail.configuration_receipt_id === "string" ? detail.configuration_receipt_id : "";
  if (cfgReceipt) {
    const valCmd = await localWebCommand(inst, auth, "TestProviderProfile", {
      projectId: null,
      payload: {
        profile_id: opts.profileId,
        profile_version: 1,
        phase: "validate_config",
        capability_set: [],
        limits: { timeout_ms: 2000, max_calls: 0, max_output_tokens: 0, max_cost_usd_micros: 0 },
        locality: "local_only",
        mandate_ref: cfgReceipt,
      },
    });
    results.validate_config = { status: valCmd.status, raw: valCmd.raw };
  }

  const expiresMs = Date.now() + 3_600_000;
  for (const ph of opts.phases) {
    const phaseTimeout =
      ph === "connect" ? (opts.connectTimeoutMs ?? 12_000) : (opts.connectTimeoutMs ?? 30_000);
    const maxCost = ph === "generation_probe" && opts.locality !== "local_only" ? 25_000 : 0;
    const setPol = await localWebCommand(inst, auth, "SetPolicy", {
      projectId: null,
      aggregateId: inst.authorityGeneration,
      expectedRevision: policyRev,
      payload: {
        scope_kind: "global",
        scope_id: "global",
        isolation_mode: "standard",
        policy_version: `pass3-probe-${String(policyRev + 1)}`,
        reason: `Mandat sonde Pass 3 (${ph})`,
        provider_probe_mandate: {
          kind: "issue",
          principal_id: opts.principalId,
          profile_id: opts.profileId,
          profile_version: 1,
          phase: ph,
          locality: opts.locality,
          capability_set: [],
          limits: {
            timeout_ms: phaseTimeout,
            max_calls: ph === "generation_probe" ? 1 : 0,
            max_output_tokens: ph === "generation_probe" ? 64 : 0,
            max_cost_usd_micros: maxCost,
          },
          expires_at_ms: expiresMs,
        },
      },
    });
    expect(setPol.status, setPol.raw).toBe(200);
    policyRev += 1;

    const polSummary = await localWebQuery(inst, auth, "ReadPolicySummary", null, {});
    const mandates = Array.isArray(polSummary.provider_probe_mandates)
      ? (polSummary.provider_probe_mandates as Record<string, unknown>[])
      : [];
    const matching = mandates.filter(
      (m) => m.profile_id === opts.profileId && m.phase === ph && m.status === "active",
    );
    const latest = matching.at(-1);
    const mandateRef = typeof latest?.mandate_ref === "string" ? latest.mandate_ref : "";
    expect(mandateRef, `mandate_ref introuvable pour phase ${ph}`).toBeTruthy();

    const probeCmd = await localWebCommand(inst, auth, "TestProviderProfile", {
      projectId: null,
      payload: {
        profile_id: opts.profileId,
        profile_version: 1,
        phase: ph,
        capability_set: [],
        limits: {
          timeout_ms: phaseTimeout,
          max_calls: ph === "generation_probe" ? 1 : 0,
          max_output_tokens: ph === "generation_probe" ? 64 : 0,
          max_cost_usd_micros: maxCost,
        },
        locality: opts.locality,
        mandate_ref: mandateRef,
      },
    });
    results[ph] = { status: probeCmd.status, raw: probeCmd.raw };
    await new Promise((r) => setTimeout(r, 1200));
  }
  return { policyRev, results };
}
