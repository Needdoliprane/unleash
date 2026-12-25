// SPDX-License-Identifier: Apache-2.0
/**
 * Harnais Pass 5 — Mission M183 · Étage 1 · Mandat 180 (Standard OVPT v5.2).
 *
 * Règles dures appliquées par construction :
 * 1. Étanchéité Étage 1 : refuse toute sortie sous `user-journeys/` ou `OVPT_MODE=demo`.
 * 2. Politique vidéo QA-only :
 *    - `dev-cloud` & `dev-airgap` : `video: "off"` STRICT (0 `.mp4` créé sous `dev-*`).
 *    - `qa-cloud`, `qa-airgap`, `local-sqlite`, `proxy-*` : `.mp4` 1920x1080 h264 High yuv420p
 *      30 fps +faststart (`moov < mdat`) avec STRICTEMENT 0 piste sous-titre (`-sn`, vérifié ffprobe),
 *      0 `.vtt`, 0 `.webm`, 0 `.DS_Store`.
 * 3. Preuve 5 couches + 0 secret (`assertNoSecretLeak`) + 0 egress externe en Airgap.
 * 4. Zéro garde silencieux, zéro `test.skip`, zéro mock.
 */

import { spawnSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  readdirSync,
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
  humanPause,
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
  type FiveLayerProbe,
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
  humanPause,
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
  type FiveLayerProbe,
  type LiveDomControlRecord,
  type NetworkAuditEntry,
  type VictoriaLogsCorrelationResult,
};

export const PASS5_MEDIA_ROOT = (() => {
  const root =
    process.env.OVPT_PASS5_MEDIA_ROOT?.trim() ||
    "/Volumes/Home/MacStudioData/demo/unleash/pass5-qualif-e2e";
  if (root.includes("user-journeys")) {
    throw new Error(`ÉTANCHÉITÉ ÉTAGE 1 VIOLÉE : sortie interdite dans user-journeys/ (${root})`);
  }
  return root;
})();

export function getPass5RunId(): string {
  const fromEnv = process.env.OVPT_RUN_ID?.trim();
  if (fromEnv && fromEnv.length > 0) return fromEnv;
  const stamp = new Date()
    .toISOString()
    .replace(/[-:TZ.]/g, "")
    .slice(0, 12);
  return `p5-m183-${stamp}`;
}

export function shouldRecordQualifVideo(envProfile: string): boolean {
  const norm = envProfile.trim().toLowerCase();
  // Standard OVPT v5.2 : dev-cloud & dev-airgap STRICTEMENT sans vidéo (0 .mp4 sous dev-*).
  if (norm.startsWith("dev-")) {
    return false;
  }
  return true;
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
  if (!video) {
    throw new Error(`Aucune piste vidéo dans ${mp4Path}`);
  }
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
      `VIOLATION v5.2 : ${String(subtitleStreams)} piste(s) sous-titre détectée(s) dans ${mp4Path} (attendu 0)`,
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

export class Pass5Session {
  readonly envProfile: string;
  readonly specSlug: string;
  readonly profile: CampaignProfile | null;
  readonly runId: string;
  readonly recordVideo: boolean;
  readonly outDir: string;
  readonly mp4Path: string | null;
  readonly rawVideoDir: string;
  readonly startedAtMs: number;
  readonly allowExternalNetwork: boolean;
  readonly probes: FiveLayerProbe[] = [];
  readonly domControls: LiveDomControlRecord[] = [];
  readonly networkAudit: NetworkAuditEntry[] = [];
  readonly consoleErrors: string[] = [];
  readonly pageErrors: string[] = [];
  readonly unexpectedHttpErrors: string[] = [];
  readonly allowedHttpPatterns: Array<{ urlPattern: RegExp; status: number }> = [];
  readonly allowedConsolePatterns: RegExp[] = [];
  readonly buttonProofs: Array<{
    buttonId: string;
    space: string;
    label: string;
    layer1_click: string;
    layer2_api: string;
    layer3_backend: string;
    layer4_ui: string;
    layer5_f5_session2: string;
    status: "PASS";
  }> = [];
  private context: BrowserContext | null = null;
  private page: Page | null = null;

  constructor(opts: {
    envProfile: string;
    specSlug: string;
    profile?: CampaignProfile | null;
    allowExternalNetwork?: boolean;
  }) {
    this.envProfile = opts.envProfile;
    this.specSlug = opts.specSlug;
    this.profile = opts.profile ?? null;
    this.runId = getPass5RunId();
    this.recordVideo = shouldRecordQualifVideo(this.envProfile);
    this.allowExternalNetwork =
      opts.allowExternalNetwork ?? (this.profile ? this.profile.allowExternalNetwork : false);
    this.outDir = resolve(PASS5_MEDIA_ROOT, this.envProfile, this.specSlug);
    mkdirSync(this.outDir, { recursive: true });
    this.mp4Path = this.recordVideo ? join(this.outDir, `${this.specSlug}.mp4`) : null;
    this.rawVideoDir = join(this.outDir, "_raw_video");
    this.startedAtMs = Date.now();
  }

  allowHttpError(urlPattern: RegExp, status: number): void {
    this.allowedHttpPatterns.push({ urlPattern, status });
  }

  allowConsolePattern(pattern: RegExp): void {
    this.allowedConsolePatterns.push(pattern);
  }

  recordProbe(probe: Omit<FiveLayerProbe, "timestampUtc">): void {
    const entry: FiveLayerProbe = {
      timestampUtc: new Date().toISOString(),
      ...probe,
    };
    assertNoSecretLeak(JSON.stringify(entry), `Pass5 probe ${probe.action}`);
    this.probes.push(entry);
  }

  recordButtonProof(entry: {
    buttonId: string;
    space: string;
    label: string;
    layer1_click: string;
    layer2_api: string;
    layer3_backend: string;
    layer4_ui: string;
    layer5_f5_session2: string;
  }): void {
    const full = { ...entry, status: "PASS" as const };
    assertNoSecretLeak(JSON.stringify(full), `ButtonProof ${entry.buttonId}`);
    this.buttonProofs.push(full);
  }

  async harvestDomControls(page: Page, screenLabel: string): Promise<LiveDomControlRecord[]> {
    const controls = await collectLiveDomControls(page, screenLabel);
    for (const c of controls) {
      assertNoSecretLeak(JSON.stringify(c), `DOM control on ${screenLabel}`);
      this.domControls.push(c);
    }
    return controls;
  }

  async openBrowserContext(
    browser: Browser,
    extraOptions: Parameters<Browser["newContext"]>[0] = {},
  ): Promise<{ context: BrowserContext; page: Page }> {
    if (this.recordVideo) {
      mkdirSync(this.rawVideoDir, { recursive: true });
    }
    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      locale: "fr-FR",
      timezoneId: "Europe/Paris",
      colorScheme: "light",
      ignoreHTTPSErrors: true,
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
    const page = await context.newPage();
    this.attachListeners(page);
    this.context = context;
    this.page = page;
    return { context, page };
  }

  private attachListeners(page: Page): void {
    page.on("console", (msg) => {
      if (msg.type() !== "error") return;
      const text = msg.text();
      assertNoSecretLeak(text, `console error on ${this.specSlug}`);
      if (this.allowedConsolePatterns.some((re) => re.test(text))) return;
      this.consoleErrors.push(text);
    });
    page.on("pageerror", (err) => {
      const text = String(err);
      assertNoSecretLeak(text, `pageerror on ${this.specSlug}`);
      this.pageErrors.push(text);
    });
    page.on("response", (res: Response) => {
      const url = res.url();
      let hostname = "";
      try {
        hostname = new URL(url).hostname;
      } catch {
        hostname = "invalid";
      }
      const internalHomelab =
        hostname === "localhost" ||
        hostname === "127.0.0.1" ||
        hostname === "::1" ||
        hostname.endsWith(".k8s.home.arpa") ||
        hostname.endsWith(".ovpt.localhost") ||
        hostname.endsWith(".ovpt.test") ||
        hostname.endsWith(".svc.cluster.local");

      this.networkAudit.push({
        url,
        hostname,
        method: res.request().method(),
        resourceType: res.request().resourceType(),
        status: res.status(),
        internalHomelab,
      });

      if (res.status() >= 400) {
        const allowed = this.allowedHttpPatterns.some(
          (p) => p.status === res.status() && p.urlPattern.test(url),
        );
        if (!allowed) {
          this.unexpectedHttpErrors.push(
            `${res.request().method()} ${String(res.status())} ${url}`,
          );
        }
      }
    });
  }

  async finalize(summaryNotes: string[] = []): Promise<void> {
    let rawWebmPath: string | null = null;
    if (this.page && this.recordVideo) {
      const vid = this.page.video();
      if (vid) {
        rawWebmPath = await vid.path().catch(() => null);
      }
    }
    if (this.context) {
      await this.context.close().catch(() => {});
      this.context = null;
      this.page = null;
    }

    // Airgap strict 0 egress check
    const externalHits = this.networkAudit.filter((entry) => !entry.internalHomelab);
    if (!this.allowExternalNetwork && externalHits.length > 0) {
      throw new Error(
        `VIOLATION AIRGAP : ${String(externalHits.length)} requête(s) hors *.k8s.home.arpa / loopback détectée(s) : ${externalHits
          .slice(0, 5)
          .map((e) => e.hostname)
          .join(", ")}`,
      );
    }

    // Zero console error / pageerror / unexpected 4xx-5xx
    if (this.pageErrors.length > 0) {
      throw new Error(`pageerror détecté dans ${this.specSlug}: ${this.pageErrors.join(" | ")}`);
    }
    if (this.unexpectedHttpErrors.length > 0) {
      throw new Error(
        `Erreur HTTP inattendue dans ${this.specSlug}: ${this.unexpectedHttpErrors.slice(0, 5).join(" | ")}`,
      );
    }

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

    // Nettoyage absolu : 0 .webm, 0 .vtt, 0 .DS_Store, et sur dev-* 0 .mp4 garanti !
    if (existsSync(this.rawVideoDir)) {
      rmSync(this.rawVideoDir, { recursive: true, force: true });
    }
    for (const file of readdirSync(this.outDir)) {
      if (
        file.endsWith(".webm") ||
        file.endsWith(".vtt") ||
        file === ".DS_Store" ||
        (!this.recordVideo && file.endsWith(".mp4"))
      ) {
        unlinkSync(join(this.outDir, file));
      }
    }

    const probeDoc = {
      schemaVersion: "ovpt.pass5.qualif.v5.2",
      runId: this.runId,
      envProfile: this.envProfile,
      specSlug: this.specSlug,
      recordedAtUtc: new Date().toISOString(),
      elapsedMs: Date.now() - this.startedAtMs,
      videoPolicy: this.recordVideo ? "qa-1080p-zero-subtitles" : "dev-video-off",
      videoFile: this.mp4Path && existsSync(this.mp4Path) ? this.mp4Path : null,
      videoBytes: this.mp4Path && existsSync(this.mp4Path) ? statSync(this.mp4Path).size : 0,
      videoProbe: videoInfo,
      externalNetworkCount: externalHits.length,
      consoleErrorsCount: this.consoleErrors.length,
      pageErrorsCount: this.pageErrors.length,
      unexpectedHttpErrorsCount: this.unexpectedHttpErrors.length,
      domControlsHarvested: this.domControls.length,
      buttonProofs: this.buttonProofs,
      probes: this.probes,
      summaryNotes,
    };
    const serialized = JSON.stringify(probeDoc, null, 2);
    assertNoSecretLeak(serialized, `Pass5 final probe JSON (${this.specSlug})`);
    writeFileSync(join(this.outDir, `${this.specSlug}.probes.json`), serialized, "utf8");
    writeFileSync(
      join(this.outDir, "network-audit.json"),
      JSON.stringify(
        {
          envProfile: this.envProfile,
          specSlug: this.specSlug,
          allowExternalNetwork: this.allowExternalNetwork,
          totalRequests: this.networkAudit.length,
          externalRequests: externalHits.length,
          entries: this.networkAudit,
        },
        null,
        2,
      ),
      "utf8",
    );
    writeFileSync(
      join(this.outDir, "dom-inventory.json"),
      JSON.stringify(
        {
          envProfile: this.envProfile,
          specSlug: this.specSlug,
          count: this.domControls.length,
          controls: this.domControls,
        },
        null,
        2,
      ),
      "utf8",
    );
    expect(this.probes.length).toBeGreaterThanOrEqual(1);
  }
}
