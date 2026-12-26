// SPDX-License-Identifier: Apache-2.0
/**
 * Studio v5.3 — Parcours Utilisateurs Démo Client Bilingues FR + EN (OVPT Unleash · Mandat 180).
 *
 * Réutilise 100 % des helpers éprouvés de `../pass5/harness` et `../pass3/harness` (zéro copier-coller).
 * Applique mécaniquement :
 * - Politique Vidéo QA-only (`qa-cloud`, `qa-airgap`, `local-sqlite` = vidéo 1080p CRF 18 + 2 pistes mov_text `fra`/`eng` ;
 *   `dev-cloud`, `dev-airgap` = `video: "off"`, `.probes.json` seul, `0` `.mp4` conservé).
 * - Vidéo cristalline (`0` texte brûlé dans les pixels), curseur & halo de clic visibles.
 * - Garde-fous 5 couches : `0` console error, `0` pageerror, `0` 5xx inattendu, `0` secret (`assertNoSecretLeak`),
 *   `0` egress externe en Airgap/Local.
 */

import {
  copyFileSync,
  existsSync,
  mkdirSync,
  readdirSync,
  rmSync,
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
  waitUnleashConnected,
  type CampaignProfile,
  type FiveLayerProbe,
  type NetworkAuditEntry,
  type VictoriaLogsCorrelationResult,
} from "../pass5/harness";
import {
  ALLOWED_PAID_MODELS,
  bootstrapLocalProjectAndPolicy,
  fetchLocalWebSession,
  injectCinemaCursorAndHalo,
  localWebCommand,
  localWebQuery,
  probeLocalSqliteProviders,
  provisionLocalSecretKey,
  runLocalProviderProbes,
  startLocalMacosUnleashStack,
  waitForPodRestartAndReady,
} from "../pass3/harness";

export {
  ALLOWED_PAID_MODELS,
  assertAiGuardReady,
  assertNoSecretLeak,
  assertOpenRouterFreeModel,
  bootstrapLocalProjectAndPolicy,
  execUnleashOpQuery,
  fetchLocalWebSession,
  getOpenRouterFreeCandidates,
  getUnleashPodName,
  humanPause,
  injectCinemaCursorAndHalo,
  kubectlEnv,
  loadActiveProfile,
  loadHandoffUser,
  loadLocalDevEnvSecrets,
  localWebCommand,
  localWebQuery,
  loginViaKeycloak,
  navigateSpace,
  probeLocalLlmReady,
  probeLocalSqliteProviders,
  probeUnleashPodNdjsonAndEnv,
  provisionLocalSecretKey,
  queryVictoriaLogsWithRetry,
  runKubectl,
  runLocalProviderProbes,
  selectAndVerifyProjectInTopBar,
  startLocalMacosUnleashStack,
  verifyCld059Keycloak,
  waitForPodRestartAndReady,
  waitUnleashConnected,
  type CampaignProfile,
  type FiveLayerProbe,
  type NetworkAuditEntry,
  type VictoriaLogsCorrelationResult,
};

export const UJ_MEDIA_ROOT =
  process.env.OVPT_UJ_MEDIA_ROOT?.trim() ||
  "/Volumes/Home/MacStudioData/demo/unleash/user-journeys";

export const UJ_JOBS_DIR =
  process.env.OVPT_UJ_JOBS_DIR?.trim() || "/Volumes/Home/MacStudioData/tmp/unleash-e2-jobs";

export interface StoryMeta {
  readonly category: "demo-journey" | "qualif+demo";
  readonly public_demo: true;
  readonly promoted_from_e2e: string | null;
  readonly title_fr: string;
  readonly title_en: string;
  readonly persona_fr: string;
  readonly persona_en: string;
  readonly promise_fr: string;
  readonly promise_en: string;
  readonly magic_moments_fr: readonly string[];
  readonly magic_moments_en: readonly string[];
  readonly limits_tested_fr: readonly string[];
  readonly limits_tested_en: readonly string[];
  readonly connected_products: readonly string[];
}

interface NarrationCue {
  readonly startSec: number;
  endSec: number;
  readonly labelFr: string;
  readonly labelEn: string;
  readonly subFr: string;
  readonly subEn: string;
}

function wrapSubtitleLines(text: string, maxCols = 80): string {
  const cleaned = text.replace(/\s+/g, " ").trim();
  if (cleaned.length <= maxCols) return cleaned;
  const words = cleaned.split(" ");
  const line1: string[] = [];
  const line2: string[] = [];
  for (const w of words) {
    const candidate = [...line1, w].join(" ");
    if (line2.length === 0 && candidate.length <= maxCols) {
      line1.push(w);
    } else {
      line2.push(w);
    }
  }
  const l1 = line1.join(" ").trim();
  const l2 = line2.join(" ").trim().slice(0, maxCols);
  return l2 ? `${l1}\n${l2}` : l1;
}

function formatVttTimestamp(sec: number): string {
  const totalMs = Math.max(0, Math.round(sec * 1000));
  const hh = Math.floor(totalMs / 3_600_000);
  const mm = Math.floor((totalMs % 3_600_000) / 60_000);
  const ss = Math.floor((totalMs % 60_000) / 1000);
  const ms = totalMs % 1000;
  return `${String(hh).padStart(2, "0")}:${String(mm).padStart(2, "0")}:${String(ss).padStart(2, "0")}.${String(ms).padStart(3, "0")}`;
}

function formatMmSs(sec: number): string {
  const total = Math.max(0, Math.floor(sec));
  const mm = Math.floor(total / 60);
  const ss = total % 60;
  return `${String(mm).padStart(2, "0")}:${String(ss).padStart(2, "0")}`;
}

export function getUjRunId(): string {
  const fromEnv = process.env.OVPT_RUN_ID?.trim();
  if (fromEnv && fromEnv.length > 0) return fromEnv;
  const stamp = new Date()
    .toISOString()
    .replace(/[-:TZ.]/g, "")
    .slice(4, 12);
  return `m183u-${stamp}`;
}

export function isVideoEnabledProfile(envDir: string): boolean {
  const norm = envDir.trim().toLowerCase();
  if (norm === "dev" || norm.startsWith("dev-")) {
    return false;
  }
  return true;
}

export class UserJourneyStudio {
  readonly envDir: string;
  readonly filmStem: string;
  readonly story: StoryMeta;
  readonly profile: CampaignProfile | null;
  readonly runId: string;
  readonly recordVideo: boolean;
  readonly allowExternalNetwork: boolean;
  readonly envOutDir: string;
  readonly rawVideoDir: string;
  readonly startedAtIso: string;
  readonly startedAtMs: number;
  readonly cues: NarrationCue[] = [];
  readonly probes: FiveLayerProbe[] = [];
  readonly networkAudit: NetworkAuditEntry[] = [];
  readonly consoleErrors: string[] = [];
  readonly pageErrors: string[] = [];
  readonly unexpectedHttpErrors: string[] = [];
  readonly allowedHttpPatterns: Array<{ urlPattern: RegExp; status: number }> = [];
  readonly allowedConsolePatterns: RegExp[] = [];

  private context: BrowserContext | null = null;
  private page: Page | null = null;
  private videoStartMs: number;

  constructor(opts: {
    readonly envDir: string;
    readonly filmStem: string;
    readonly story: StoryMeta;
    readonly profile?: CampaignProfile | null;
    readonly allowExternalNetwork?: boolean;
  }) {
    this.envDir = opts.envDir;
    this.filmStem = opts.filmStem;
    this.story = opts.story;
    this.profile = opts.profile ?? null;
    this.runId = getUjRunId();
    this.recordVideo = isVideoEnabledProfile(opts.envDir);
    this.allowExternalNetwork =
      opts.allowExternalNetwork ?? (this.profile ? this.profile.allowExternalNetwork : false);
    this.envOutDir = resolve(UJ_MEDIA_ROOT, this.envDir);
    this.rawVideoDir = resolve(UJ_JOBS_DIR, `_raw_${this.envDir}__${this.filmStem}`);
    this.startedAtIso = new Date().toISOString();
    this.startedAtMs = Date.now();
    this.videoStartMs = this.startedAtMs;

    mkdirSync(this.envOutDir, { recursive: true });
    mkdirSync(UJ_JOBS_DIR, { recursive: true });
    loadLocalDevEnvSecrets();
  }

  allowHttpError(urlPattern: RegExp, status: number): void {
    this.allowedHttpPatterns.push({ urlPattern, status });
  }

  allowConsolePattern(pattern: RegExp): void {
    this.allowedConsolePatterns.push(pattern);
  }

  async openBrowserContext(
    browser: Browser,
    extraOptions: Parameters<Browser["newContext"]>[0] = {},
  ): Promise<{ context: BrowserContext; page: Page }> {
    if (this.recordVideo) {
      rmSync(this.rawVideoDir, { recursive: true, force: true });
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
    this.videoStartMs = Date.now();
    if (this.recordVideo) {
      await injectCinemaCursorAndHalo(page);
    }
    this.attachListeners(page);
    this.context = context;
    this.page = page;
    return { context, page };
  }

  attachListeners(page: Page): void {
    page.on("console", (msg) => {
      if (msg.type() !== "error") return;
      const text = msg.text();
      assertNoSecretLeak(text, `console error on ${this.filmStem}`);
      if (text.includes("Failed to load resource") && this.allowedHttpPatterns.length > 0) {
        return;
      }
      if (this.allowedConsolePatterns.some((re) => re.test(text))) return;
      this.consoleErrors.push(text);
    });
    page.on("pageerror", (err) => {
      const text = String(err);
      assertNoSecretLeak(text, `pageerror on ${this.filmStem}`);
      this.pageErrors.push(text);
    });
    page.on("response", (res: Response) => {
      const url = res.url();
      let hostname = "";
      try {
        hostname = new URL(url).hostname.toLowerCase();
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
        url: url.replace(/\?.*$/, ""),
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
            `${res.request().method()} ${String(res.status())} ${url.replace(/\?.*$/, "")}`,
          );
        }
      }
    });
  }

  /**
   * Pose un repère narratif bilingue FR + EN (VTT + Chapitre) sans jamais incruster de texte
   * dans les pixels vidéo, puis marque une pause lisible en mode QA/Local (`demo`).
   */
  async narrate(
    page: Page,
    labelFr: string,
    labelEn: string,
    subFr: string,
    subEn: string,
    pauseMs = 2_800,
  ): Promise<void> {
    assertNoSecretLeak(`${labelFr}\n${labelEn}\n${subFr}\n${subEn}`, `narration ${this.filmStem}`);
    const nowSec = Math.max(0.2, (Date.now() - this.videoStartMs) / 1000);
    const prev = this.cues[this.cues.length - 1];
    if (prev && prev.endSec > nowSec - 0.1) {
      prev.endSec = Math.max(prev.startSec + 0.8, nowSec - 0.1);
    }
    const holdSec = Math.max(3.4, Math.min(6.0, pauseMs / 1000 + 1.6));
    this.cues.push({
      startSec: nowSec,
      endSec: nowSec + holdSec,
      labelFr: labelFr.trim(),
      labelEn: labelEn.trim(),
      subFr: wrapSubtitleLines(subFr, 82),
      subEn: wrapSubtitleLines(subEn, 82),
    });
    const actualPause = this.recordVideo ? pauseMs : Math.min(180, Math.round(pauseMs / 15));
    await page.waitForTimeout(actualPause);
    const bodyText = await page.evaluate(() => document.body.innerText).catch(() => "");
    assertNoSecretLeak(bodyText, `DOM during ${this.filmStem}:${labelFr}`);
  }

  async typeHuman(_page: Page, locator: ReturnType<Page["locator"]>, value: string): Promise<void> {
    await locator.click();
    await locator.fill("");
    if (this.recordVideo) {
      await locator.pressSequentially(value, { delay: 48 });
    } else {
      await locator.fill(value);
    }
  }

  recordProbe(probe: Omit<FiveLayerProbe, "timestampUtc">): void {
    const entry: FiveLayerProbe = {
      timestampUtc: new Date().toISOString(),
      ...probe,
    };
    assertNoSecretLeak(JSON.stringify(entry), `probe ${this.filmStem}:${probe.action}`);
    this.probes.push(entry);
  }

  async finalize(summaryNotes: readonly string[] = []): Promise<void> {
    let rawWebmPath: string | null = null;
    if (this.page && this.recordVideo) {
      await this.page.waitForTimeout(1_400);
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

    const externalHits = this.networkAudit.filter((entry) => !entry.internalHomelab);
    if (!this.allowExternalNetwork && externalHits.length > 0) {
      throw new Error(
        `VIOLATION AIRGAP/LOCAL : ${String(externalHits.length)} requête(s) externe(s) dans ${this.filmStem} : ${externalHits
          .slice(0, 5)
          .map((e) => e.hostname)
          .join(", ")}`,
      );
    }
    if (this.pageErrors.length > 0) {
      throw new Error(`pageerror dans ${this.filmStem}: ${this.pageErrors.join(" | ")}`);
    }
    if (this.unexpectedHttpErrors.length > 0) {
      throw new Error(
        `Erreur HTTP inattendue dans ${this.filmStem}: ${this.unexpectedHttpErrors.slice(0, 5).join(" | ")}`,
      );
    }
    if (this.consoleErrors.length > 0) {
      throw new Error(
        `console.error dans ${this.filmStem}: ${this.consoleErrors.slice(0, 5).join(" | ")}`,
      );
    }

    const hosts: Record<string, number> = {};
    const statusBuckets = { "2xx": 0, "3xx": 0, "4xx": 0, "5xx": 0 };
    for (const entry of this.networkAudit) {
      hosts[entry.hostname] = (hosts[entry.hostname] ?? 0) + 1;
      const st = entry.status ?? 0;
      if (st >= 200 && st < 300) statusBuckets["2xx"] += 1;
      else if (st >= 300 && st < 400) statusBuckets["3xx"] += 1;
      else if (st >= 400 && st < 500) statusBuckets["4xx"] += 1;
      else if (st >= 500) statusBuckets["5xx"] += 1;
    }

    const probesJsonAbs = join(this.envOutDir, `${this.filmStem}.probes.json`);
    const probeDoc = {
      schema_version: "ovpt.unleash.user-journey.probes.v5.3",
      film_stem: this.filmStem,
      campaign_id: this.envDir,
      env: this.profile?.env ?? (this.envDir === "local-sqlite" ? "local" : "qa"),
      profile: this.profile?.profile ?? (this.envDir === "local-sqlite" ? "local-sqlite" : "cloud"),
      namespace: this.profile?.namespace ?? "local-sqlite",
      base_url: this.profile?.unleashUrl ?? "http://127.0.0.1",
      run_id: this.runId,
      entity_prefix: `e2e-${this.runId}-`,
      video_recorded: this.recordVideo,
      started_at: this.startedAtIso,
      completed_at: new Date().toISOString(),
      elapsed_ms: Date.now() - this.startedAtMs,
      network_summary: {
        total_requests: this.networkAudit.length,
        hosts,
        status_buckets: statusBuckets,
        external_host_leaks: externalHits.map((e) => `${e.method} ${e.hostname}`),
        unexpected_5xx: this.unexpectedHttpErrors.filter((e) => /\s5\d\d\s/.test(e)),
        unexpected_http_errors: this.unexpectedHttpErrors,
        console_errors: this.consoleErrors,
        page_errors: this.pageErrors,
      },
      probes: this.probes,
      summary_notes: summaryNotes,
      verdict: "PASS" as const,
    };
    const serializedProbes = JSON.stringify(probeDoc, null, 2) + "\n";
    assertNoSecretLeak(serializedProbes, `probes.json (${this.filmStem})`);
    writeFileSync(probesJsonAbs, serializedProbes, "utf8");

    if (this.recordVideo) {
      let sourceWebm = rawWebmPath;
      if ((!sourceWebm || !existsSync(sourceWebm)) && existsSync(this.rawVideoDir)) {
        const files = readdirSync(this.rawVideoDir).filter((f) => f.endsWith(".webm"));
        if (files[0]) sourceWebm = join(this.rawVideoDir, files[0]);
      }
      if (!sourceWebm || !existsSync(sourceWebm)) {
        throw new Error(`Enregistrement vidéo .webm absent pour ${this.envDir}/${this.filmStem}`);
      }

      if (this.cues.length === 0) {
        this.cues.push({
          startSec: 1.0,
          endSec: 5.0,
          labelFr: this.story.title_fr,
          labelEn: this.story.title_en,
          subFr: wrapSubtitleLines(this.story.promise_fr, 82),
          subEn: wrapSubtitleLines(this.story.promise_en, 82),
        });
      }

      const frLines = ["WEBVTT", ""];
      const enLines = ["WEBVTT", ""];
      const chaptersJson: Array<{ time_s: number; label_fr: string; label_en: string }> = [
        { time_s: 0, label_fr: "Introduction & Contexte", label_en: "Introduction & Context" },
      ];
      const chaptersTxt: string[] = ["00:00 Introduction & Contexte"];

      for (const cue of this.cues) {
        frLines.push(
          `${formatVttTimestamp(cue.startSec)} --> ${formatVttTimestamp(cue.endSec)}`,
          cue.subFr,
          "",
        );
        enLines.push(
          `${formatVttTimestamp(cue.startSec)} --> ${formatVttTimestamp(cue.endSec)}`,
          cue.subEn,
          "",
        );
        chaptersJson.push({
          time_s: Math.round(cue.startSec * 100) / 100,
          label_fr: cue.labelFr,
          label_en: cue.labelEn,
        });
        chaptersTxt.push(`${formatMmSs(cue.startSec)} ${cue.labelFr}`);
      }

      const frVttAbs = join(this.envOutDir, `${this.filmStem}.fr.vtt`);
      const enVttAbs = join(this.envOutDir, `${this.filmStem}.en.vtt`);
      const chaptersJsonAbs = join(this.envOutDir, `${this.filmStem}.chapters.json`);
      const chaptersTxtAbs = join(this.envOutDir, `${this.filmStem}.chapters.txt`);
      const storyJsonAbs = join(this.envOutDir, `${this.filmStem}.story.json`);
      const mp4Abs = join(this.envOutDir, `${this.filmStem}.mp4`);
      const keyframesDirAbs = join(this.envOutDir, `${this.filmStem}.keyframes`);

      const frContent = frLines.join("\n");
      const enContent = enLines.join("\n");
      const storyContent = JSON.stringify(this.story, null, 2) + "\n";
      assertNoSecretLeak(frContent, `.fr.vtt (${this.filmStem})`);
      assertNoSecretLeak(enContent, `.en.vtt (${this.filmStem})`);
      assertNoSecretLeak(storyContent, `.story.json (${this.filmStem})`);

      writeFileSync(frVttAbs, frContent, "utf8");
      writeFileSync(enVttAbs, enContent, "utf8");
      writeFileSync(chaptersJsonAbs, JSON.stringify(chaptersJson, null, 2) + "\n", "utf8");
      writeFileSync(chaptersTxtAbs, chaptersTxt.join("\n") + "\n", "utf8");
      writeFileSync(storyJsonAbs, storyContent, "utf8");

      const stagedWebm = join(UJ_JOBS_DIR, `${this.envDir}__${this.filmStem}.webm`);
      copyFileSync(sourceWebm, stagedWebm);
      rmSync(this.rawVideoDir, { recursive: true, force: true });

      const jobPath = join(UJ_JOBS_DIR, `${this.envDir}__${this.filmStem}.job.json`);
      writeFileSync(
        jobPath,
        JSON.stringify(
          {
            env_dir: this.envDir,
            film_stem: this.filmStem,
            staged_webm: stagedWebm,
            mp4_abs: mp4Abs,
            fr_vtt_abs: frVttAbs,
            en_vtt_abs: enVttAbs,
            probes_json_abs: probesJsonAbs,
            keyframes_dir_abs: keyframesDirAbs,
          },
          null,
          2,
        ) + "\n",
        "utf8",
      );
    } else {
      // Politique QA-Only stricte : garantir ZERO .mp4 / .webm / .vtt sous dev-* !
      for (const file of readdirSync(this.envOutDir)) {
        if (
          file === `${this.filmStem}.mp4` ||
          file === `${this.filmStem}.webm` ||
          file === `${this.filmStem}.fr.vtt` ||
          file === `${this.filmStem}.en.vtt` ||
          file === ".DS_Store"
        ) {
          unlinkSync(join(this.envOutDir, file));
        }
      }
    }

    expect(this.probes.length).toBeGreaterThanOrEqual(1);
  }
}
