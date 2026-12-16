// SPDX-License-Identifier: Apache-2.0
/**
 * DÉMO 42 — Mandat 58 v4 : Parité Triple-Client `INV-002` (`CLI` + `TUI Ratatui` en vrai PTY
 * + `Web UI` connectés simultanément au MÊME `unleashd`), Supply-Chain signée Ed25519 RFC 8785
 * (`unleash update check`, `ADR-14`/`Q-16` : signature valide PASS, altération 1-bit rejetée,
 * anti-downgrade rejeté, garde canal `beta` sur `stable` rejeté), `Connecteurs` (`ConnectorSetup`),
 * `Paramètres → Budgets & Capacité` (plafond USD global + Recharts) & cycle de vie complet
 * d'une compétence (`DeprecateSkillVersion` / `RevokeSkillVersion` + `CreateRoleDraft`) + `F5`.
 *
 * Politique ZÉRO-MOCK : vrai `unleashd` SQLite v36, vrai `unleash web serve`, vrai `unleash` CLI,
 * vrai `unleash tui` dans un PTY macOS réel, vraie paire de clés Ed25519 + serveur HTTP de
 * manifeste local, 0 `page.route(...)`, 0 secret.
 */
import { execFileSync, spawn, spawnSync, type ChildProcess } from "node:child_process";
import { createHash, generateKeyPairSync, randomUUID, sign as cryptoSign } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  liveMarker,
  launchTokenHeaders,
  readDemoManifest,
  waitForLaunchTokenFile,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

const DEMO_ID =
  "42-m58-parite-triple-client-cli-tui-web-connecteurs-budgets-et-supply-chain-ed25519";

interface SqliteMetrics {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly events_total: number;
  readonly projects_total: number;
  readonly replay_workers_active: number;
  readonly capacity_reservations_held: number;
}

interface CommandReceiptBody {
  readonly command_id?: string;
  readonly aggregate_id?: string;
  readonly new_revision?: number;
  readonly result_ref?: string | null;
}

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

function resolveBinaries(manifest: ReturnType<typeof readDemoManifest>): {
  unleashBin: string;
  unleashdBin: string;
  distDir: string;
} {
  const targetDir =
    manifest.binsDir ||
    process.env.CARGO_TARGET_DIR?.trim() ||
    "/Volumes/Home/MacStudioData/Caches/unleash-cargo-target/debug";
  const baseBins =
    existsSync(join(targetDir, "unleash")) ||
    targetDir.endsWith("/debug") ||
    targetDir.endsWith("/release")
      ? targetDir
      : join(targetDir, "debug");
  const unleashBin = process.env.UNLEASH_BIN?.trim() || join(baseBins, "unleash");
  const unleashdBin = process.env.UNLEASH_DAEMON_BIN?.trim() || join(baseBins, "unleashd");
  const distDir =
    manifest.distDir || process.env.UNLEASH_WEB_DIST_DIR?.trim() || resolve(process.cwd(), "dist");
  if (
    !existsSync(unleashBin) ||
    !existsSync(unleashdBin) ||
    !existsSync(join(distDir, "index.html"))
  ) {
    throw new Error(`Binaires ou dist introuvables : ${unleashBin}, ${unleashdBin}, ${distDir}`);
  }
  return { unleashBin, unleashdBin, distDir };
}

function canonicalJsonBytes(value: unknown): Buffer {
  const sortRec = (v: unknown): unknown => {
    if (Array.isArray(v)) return v.map(sortRec);
    if (v !== null && typeof v === "object") {
      const rec = v as Record<string, unknown>;
      const out: Record<string, unknown> = {};
      for (const k of Object.keys(rec).sort()) {
        out[k] = sortRec(rec[k]);
      }
      return out;
    }
    return v;
  };
  return Buffer.from(JSON.stringify(sortRec(value)), "utf8");
}

async function runCli(
  bin: string,
  args: string[],
): Promise<{
  status: number;
  stdout: string;
  stderr: string;
  json: Record<string, unknown> | null;
}> {
  return new Promise((resolveProc) => {
    const child = spawn(bin, args, {
      env: { ...process.env, RUST_LOG: "error" },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (d: Buffer) => {
      stdout += d.toString("utf8");
    });
    child.stderr.on("data", (d: Buffer) => {
      stderr += d.toString("utf8");
    });
    child.once("close", (code) => {
      let parsed: Record<string, unknown> | null = null;
      try {
        parsed = JSON.parse(stdout.trim()) as Record<string, unknown>;
      } catch {
        parsed = null;
      }
      resolveProc({ status: code ?? 1, stdout, stderr, json: parsed });
    });
  });
}

async function waitForDaemonReady(proc: ChildProcess, timeoutMs = 20_000): Promise<string> {
  return new Promise((resolveSocket, reject) => {
    let buffer = "";
    let stderrBuf = "";
    const timer = setTimeout(() => {
      reject(new Error(`Timeout prêt unleashd (stderr=${stderrBuf})`));
    }, timeoutMs);
    proc.stderr?.on("data", (chunk: Buffer) => {
      stderrBuf += chunk.toString("utf8");
    });
    proc.stdout?.on("data", (chunk: Buffer) => {
      buffer += chunk.toString("utf8");
      for (const line of buffer.split("\n")) {
        const trimmed = line.trim();
        if (!trimmed.startsWith("{")) continue;
        try {
          const parsed = JSON.parse(trimmed) as { socket_path?: string };
          if (typeof parsed.socket_path === "string" && parsed.socket_path.length > 0) {
            clearTimeout(timer);
            resolveSocket(parsed.socket_path);
            return;
          }
        } catch {
          // ignore partial
        }
      }
    });
    proc.once("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`unleashd terminé (exit=${String(code)}, stderr=${stderrBuf})`));
    });
  });
}

async function waitHealthz(url: string, timeoutMs = 20_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(url);
      if (res.ok) return;
    } catch {
      // attente
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`Timeout attente ${url}`);
}

async function stopProcess(proc: ChildProcess | null): Promise<void> {
  if (!proc || proc.killed || proc.exitCode !== null) return;
  proc.kill("SIGTERM");
  await new Promise<void>((resolveStop) => {
    const t = setTimeout(() => {
      try {
        proc.kill("SIGKILL");
      } catch {
        // ignore
      }
      resolveStop();
    }, 5_000);
    proc.once("exit", () => {
      clearTimeout(t);
      resolveStop();
    });
  });
}

function probeSqliteDataDir(dataDir: string): SqliteMetrics {
  const script = [
    "import json, pathlib, sqlite3, sys",
    "root = pathlib.Path(sys.argv[1])",
    "dbs = [p for p in root.rglob('unleash-authority.db') if 'backup' not in str(p).lower()]",
    "if not dbs:",
    "    raise SystemExit('unleash-authority.db introuvable dans ' + str(root))",
    "db = sqlite3.connect(f'file:{dbs[0]}?mode=ro', uri=True)",
    "uv = db.execute('PRAGMA user_version').fetchone()[0]",
    "ic = db.execute('PRAGMA integrity_check').fetchone()[0]",
    "ev = db.execute('SELECT count(*) FROM events').fetchone()[0]",
    "pr = db.execute('SELECT count(*) FROM projects').fetchone()[0]",
    "rw = db.execute(\"SELECT count(*) FROM replay_workers WHERE state IN ('active','running','starting')\").fetchone()[0]",
    "cr = db.execute(\"SELECT count(*) FROM capacity_reservations WHERE state IN ('held','active','pending')\").fetchone()[0]",
    "print(json.dumps({'user_version': uv, 'integrity_ok': ic == 'ok', 'events_total': ev, 'projects_total': pr, 'replay_workers_active': rw, 'capacity_reservations_held': cr}))",
  ].join("\n");
  const out = spawnSync("python3", ["-c", script, dataDir], { encoding: "utf8" });
  if (out.status !== 0) {
    throw new Error(`Sonde SQLite échouée : ${out.stderr}`);
  }
  return JSON.parse(out.stdout.trim()) as SqliteMetrics;
}

interface WebSessionAuth {
  readonly csrf: string;
  readonly cookie: string;
}

async function fetchCsrfToken(baseUrl: string, launchToken?: string): Promise<WebSessionAuth> {
  const res = await fetch(
    `${baseUrl}/api/v1/auth/status`,
    launchToken ? { headers: launchTokenHeaders(launchToken) } : undefined,
  );
  if (!res.ok) throw new Error(`auth/status HTTP ${String(res.status)}`);
  const setCookies =
    typeof res.headers.getSetCookie === "function"
      ? res.headers.getSetCookie()
      : [res.headers.get("set-cookie") ?? ""].filter(Boolean);
  const cookie = setCookies
    .map((c) => c.split(";")[0] ?? "")
    .filter(Boolean)
    .join("; ");
  const parsed = (await res.json()) as { csrf_token?: string };
  return { csrf: parsed.csrf_token ?? "", cookie };
}

async function webQuery(
  baseUrl: string,
  auth: WebSessionAuth,
  op: string,
  projectId: string | null,
  payload: Record<string, unknown> = {},
): Promise<Record<string, unknown>> {
  const res = await fetch(`${baseUrl}/api/v1/query/${op}`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      origin: baseUrl,
      "sec-fetch-site": "same-origin",
      "x-unleash-csrf": auth.csrf,
      ...(auth.cookie ? { cookie: auth.cookie } : {}),
    },
    body: JSON.stringify({ project_id: projectId, payload }),
  });
  const text = await res.text();
  if (!res.ok) {
    throw new Error(`Query ${op} HTTP ${String(res.status)}: ${text}`);
  }
  const parsed = JSON.parse(text) as { result?: Record<string, unknown> };
  return parsed.result ?? {};
}

async function webCommand(
  baseUrl: string,
  auth: WebSessionAuth,
  op: string,
  opts: {
    projectId: string | null;
    aggregateId?: string;
    expectedRevision?: number;
    payload: Record<string, unknown>;
  },
): Promise<{ status: number; body: CommandReceiptBody; raw: string }> {
  const res = await fetch(`${baseUrl}/api/v1/command/${op}`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      origin: baseUrl,
      "sec-fetch-site": "same-origin",
      "x-unleash-csrf": auth.csrf,
      ...(auth.cookie ? { cookie: auth.cookie } : {}),
    },
    body: JSON.stringify({
      command_id: randomUUID(),
      project_id: opts.projectId,
      aggregate_id: opts.aggregateId ?? randomUUID(),
      expected_revision: opts.expectedRevision ?? 0,
      payload: opts.payload,
    }),
  });
  const raw = await res.text();
  let body: CommandReceiptBody = {};
  try {
    body = JSON.parse(raw) as CommandReceiptBody;
  } catch {
    body = {};
  }
  return { status: res.status, body, raw };
}

test.describe("Démo 42 — Parité Triple-Client (CLI + TUI PTY + Web), Supply-Chain Ed25519, Connecteurs & Budgets", () => {
  test("Ed25519 update check (valide/tamper/downgrade/canal) + CLI & TUI Ratatui PTY sur même unleashd + Connecteurs + Budgets USD + Dépréciation/Révocation Compétence", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const marker = liveMarker("M58-TRIPLE-ED25519");

    // === PHASE 1 : Supply-Chain Ed25519 RFC 8785 réelle (`unleash update check`, ADR-14 / Q-16) ===
    const { publicKey, privateKey } = generateKeyPairSync("ed25519");
    const spkiDer = publicKey.export({ format: "der", type: "spki" });
    const publicKeyHex = spkiDer.subarray(spkiDer.length - 32).toString("hex");
    expect(publicKeyHex).toHaveLength(64);

    const domainPrefix = Buffer.from("ovpt.unleash.release_manifest.v1\0", "utf8");
    const dummyAssetSha = createHash("sha256")
      .update("unleash-release-v1.9.0-artifact")
      .digest("hex");
    const targetPlatform =
      process.arch === "arm64" ? "aarch64-apple-darwin" : "x86_64-apple-darwin";
    const keyId = "ovpt-release-2026-q4";

    const signRelease = (releaseManifest: Record<string, unknown>) => {
      const canonical = canonicalJsonBytes(releaseManifest);
      const msg = Buffer.concat([domainPrefix, canonical]);
      const sig = cryptoSign(null, msg, privateKey);
      return {
        manifest: releaseManifest,
        signature: {
          key_id: keyId,
          signature_base64: sig.toString("base64"),
        },
      };
    };

    const validManifest = signRelease({
      schema_version: 1,
      version: "1.9.0",
      channel: "stable",
      platform: targetPlatform,
      asset_url: "https://releases.unleash.example/v1.9.0/unleash.tar.gz",
      sha256: dummyAssetSha,
      size_bytes: 1_048_576,
      min_compatible_version: "1.0.0",
    });

    const tamperedManifest = {
      manifest: { ...validManifest.manifest, version: "1.9.1" },
      signature: validManifest.signature,
    };

    const downgradeManifest = signRelease({
      schema_version: 1,
      version: "0.9.0",
      channel: "stable",
      platform: targetPlatform,
      asset_url: "https://releases.unleash.example/v0.9.0/unleash.tar.gz",
      sha256: dummyAssetSha,
      size_bytes: 1_048_576,
    });

    const betaManifest = signRelease({
      schema_version: 1,
      version: "2.0.0-beta.1",
      channel: "beta",
      platform: targetPlatform,
      asset_url: "https://releases.unleash.example/v2.0.0-beta.1/unleash.tar.gz",
      sha256: dummyAssetSha,
      size_bytes: 1_048_576,
    });

    const updatePort = await getFreePort();
    const updateServer = http.createServer((req, res) => {
      const map: Record<string, unknown> = {
        "/valid.json": validManifest,
        "/tampered.json": tamperedManifest,
        "/downgrade.json": downgradeManifest,
        "/beta.json": betaManifest,
      };
      const payload = map[req.url ?? ""];
      if (!payload) {
        res.writeHead(404);
        res.end();
        return;
      }
      const buf = Buffer.from(JSON.stringify(payload), "utf8");
      res.writeHead(200, {
        "content-type": "application/json",
        "content-length": String(buf.length),
      });
      res.end(buf);
    });
    await new Promise<void>((resolveListen) => {
      updateServer.listen(updatePort, "127.0.0.1", () => {
        resolveListen();
      });
    });

    const updateBase = `http://127.0.0.1:${String(updatePort)}`;
    const updValid = await runCli(unleashBin, [
      "update",
      "check",
      "--json",
      "--manifest-url",
      `${updateBase}/valid.json`,
      "--public-key-hex",
      publicKeyHex,
      "--key-id",
      keyId,
      "--channel",
      "stable",
      "--current-version",
      "1.0.0",
      "--platform",
      targetPlatform,
      "--allow-insecure-loopback-http",
    ]);
    expect(updValid.status, `update check valid failed: ${updValid.stderr}`).toBe(0);

    const updTampered = await runCli(unleashBin, [
      "update",
      "check",
      "--json",
      "--manifest-url",
      `${updateBase}/tampered.json`,
      "--public-key-hex",
      publicKeyHex,
      "--key-id",
      keyId,
      "--channel",
      "stable",
      "--current-version",
      "1.0.0",
      "--platform",
      targetPlatform,
      "--allow-insecure-loopback-http",
    ]);
    expect(updTampered.status).not.toBe(0);

    const updDowngrade = await runCli(unleashBin, [
      "update",
      "check",
      "--json",
      "--manifest-url",
      `${updateBase}/downgrade.json`,
      "--public-key-hex",
      publicKeyHex,
      "--key-id",
      keyId,
      "--channel",
      "stable",
      "--current-version",
      "1.0.0",
      "--platform",
      targetPlatform,
      "--allow-insecure-loopback-http",
    ]);
    expect(updDowngrade.status).not.toBe(0);

    const updBetaOnStable = await runCli(unleashBin, [
      "update",
      "check",
      "--json",
      "--manifest-url",
      `${updateBase}/beta.json`,
      "--public-key-hex",
      publicKeyHex,
      "--key-id",
      keyId,
      "--channel",
      "stable",
      "--current-version",
      "1.0.0",
      "--platform",
      targetPlatform,
      "--allow-insecure-loopback-http",
    ]);
    expect(updBetaOnStable.status).not.toBe(0);

    await new Promise<void>((resolveClose) => {
      updateServer.close(() => {
        resolveClose();
      });
    });

    // === PHASE 2 : 1 Seul Daemon `unleashd` Unix 0600 partagé entre CLI, TUI Ratatui PTY & Web UI ===
    const workDir = mkdtempSync("/tmp/u42-");
    const dataDir = join(workDir, "d");
    const rdvDir = join(workDir, "r");
    mkdirSync(dataDir, { recursive: true, mode: 0o700 });
    mkdirSync(rdvDir, { recursive: true, mode: 0o700 });
    chmodSync(dataDir, 0o700);
    chmodSync(rdvDir, 0o700);

    let daemonProc: ChildProcess | null = null;
    let webProc: ChildProcess | null = null;
    let context: Awaited<ReturnType<typeof browser.newContext>> | null = null;

    try {
      daemonProc = spawn(
        unleashdBin,
        ["--data-root", dataDir, "--rendezvous-dir", rdvDir, "--foreground", "--ready-json"],
        { env: { ...process.env, UNLEASH_LIVE_TESTS: "0" }, stdio: ["ignore", "pipe", "pipe"] },
      );
      const socketPath = await waitForDaemonReady(daemonProc);
      const webPort = await getFreePort();
      const launchTokenFile = join(workDir, "unleash-web.launch-token");
      webProc = spawn(
        unleashBin,
        [
          "web",
          "serve",
          "--socket",
          socketPath,
          "--listen",
          `127.0.0.1:${String(webPort)}`,
          "--auth-mode",
          "none",
          "--dist-dir",
          distDir,
          "--launch-token-file",
          launchTokenFile,
        ],
        { env: { ...process.env }, stdio: ["ignore", "pipe", "pipe"] },
      );
      const baseUrl = `http://127.0.0.1:${String(webPort)}`;
      await waitHealthz(`${baseUrl}/healthz`);
      const launchToken = await waitForLaunchTokenFile(launchTokenFile);
      const csrf = await fetchCsrfToken(baseUrl, launchToken);

      // Client 1 (CLI)
      const cliCreate = await runCli(unleashBin, [
        "--socket",
        socketPath,
        "--json",
        "project",
        "create",
        "--name",
        "Astérive Triple-Client INV-002",
      ]);
      expect(cliCreate.status, `CLI project create failed: ${cliCreate.stderr}`).toBe(0);
      const cliReceipt = (cliCreate.json?.receipt ?? cliCreate.json ?? {}) as Record<
        string,
        unknown
      >;
      const projectId = typeof cliReceipt.aggregate_id === "string" ? cliReceipt.aggregate_id : "";
      expect(projectId).toMatch(/^[0-9a-f-]{36}$/);

      const cliStatus = await runCli(unleashBin, ["--socket", socketPath, "--json", "status"]);
      expect(cliStatus.status).toBe(0);

      // Client 2 (TUI Ratatui réel dans un PTY macOS) : connecte au MÊME socket Unix, navigue 2 -> 3 -> ? -> q
      const tuiPtyScript = [
        "import os, pty, select, subprocess, time, sys",
        "master, slave = pty.openpty()",
        "env = dict(os.environ)",
        "env['TERM'] = 'xterm-256color'",
        "env['COLUMNS'] = '120'",
        "env['LINES'] = '36'",
        "proc = subprocess.Popen([sys.argv[1], '--socket', sys.argv[2], 'tui'], stdin=slave, stdout=slave, stderr=slave, env=env, close_fds=True)",
        "os.close(slave)",
        "buf = bytearray()",
        "def drain(dur):",
        "    end = time.time() + dur",
        "    while time.time() < end:",
        "        r, _, _ = select.select([master], [], [], 0.1)",
        "        if r:",
        "            try:",
        "                chunk = os.read(master, 8192)",
        "                if not chunk: break",
        "                buf.extend(chunk)",
        "            except OSError: break",
        "drain(1.4)",
        "for key in (b'2', b'3', b'?', b'q'):",
        "    os.write(master, key)",
        "    drain(0.35)",
        "try:",
        "    rc = proc.wait(timeout=5)",
        "except subprocess.TimeoutExpired:",
        "    proc.terminate()",
        "    rc = proc.wait(timeout=3)",
        "os.close(master)",
        "text = buf.decode('utf-8', errors='replace')",
        "print(f'TUI_RC={rc}')",
        "print(f'TUI_BYTES={len(text)}')",
        "print('HAS_UNLEASH=' + ('1' if ('Unleash' in text or 'Vue' in text or 'Pr' in text) else '0'))",
        "sys.exit(0 if rc == 0 else 1)",
      ].join("\n");
      const tuiProbeOut = execFileSync("python3", ["-c", tuiPtyScript, unleashBin, socketPath], {
        encoding: "utf8",
        timeout: 25_000,
      });
      expect(tuiProbeOut).toContain("TUI_RC=0");
      expect(tuiProbeOut).toContain("HAS_UNLEASH=1");

      const cliHealthAfterTui = await runCli(unleashBin, [
        "--socket",
        socketPath,
        "--json",
        "health",
      ]);
      expect(cliHealthAfterTui.status).toBe(0);

      // Préparer une compétence publiée pour tester Déprécier + Révoquer dans l'Atelier Compétences
      const intentId = randomUUID();
      const declIntent = await webCommand(baseUrl, csrf, "DeclareWorkIntent", {
        projectId,
        aggregateId: intentId,
        expectedRevision: 0,
        payload: {
          category: "technical_resource",
          objective: "Gouverner le cycle de vie d'une compétence",
          mission_id: null,
          constraints: [],
          deadline_at: null,
        },
      });
      expect(declIntent.status, declIntent.raw).toBe(200);
      const intentAggId = declIntent.body.aggregate_id ?? intentId;
      const intentRev = declIntent.body.new_revision ?? 1;

      const discQueryId = randomUUID();
      const discRes = await webCommand(baseUrl, csrf, "DiscoverResources", {
        projectId,
        aggregateId: discQueryId,
        expectedRevision: 0,
        payload: {
          intent_id: intentAggId,
          intent_revision: intentRev,
          resource_kinds: ["technical_resource"],
          query: "conformite-cycle",
          scope: {
            project_id: projectId,
            repo_ids: [],
            source_binding_ids: [],
            registry_scopes: ["project"],
          },
          consumer_context_ref: null,
          include_unmerged: false,
          required_freshness: "current_or_explicitly_partial",
          limit: 25,
        },
      });
      expect(discRes.status, discRes.raw).toBe(200);
      const queryAggId = discRes.body.aggregate_id ?? discQueryId;
      const discResultRef = discRes.body.result_ref ?? `discovery-query:${queryAggId}`;
      const rcptInfo = await webQuery(baseUrl, csrf, "GetCommandReceipt", projectId, {
        command_id: discRes.body.command_id,
        result_ref: discResultRef,
      });
      const catRev = typeof rcptInfo.catalog_revision === "number" ? rcptInfo.catalog_revision : 0;
      const discDecisionId = randomUUID();
      const recDec = await webCommand(baseUrl, csrf, "RecordDiscoveryDecision", {
        projectId,
        aggregateId: discDecisionId,
        expectedRevision: 0,
        payload: {
          intent_id: intentAggId,
          intent_revision: intentRev,
          query_ids: [queryAggId],
          purpose: "pre_creation",
          decision: "create",
          strategy: "new",
          candidate_ids: [],
          justification: "Compétence soumise au cycle publication -> dépréciation -> révocation",
          target_resource_id: null,
          target_version_ref: null,
          supersedes_receipt_id: null,
          creation_use_id: null,
          expected_catalog_revision: catRev,
        },
      });
      expect(recDec.status, recDec.raw).toBe(200);
      const discReceiptId = (recDec.body.result_ref ?? "").replace(/^discovery-receipt:/, "");
      expect(discReceiptId, recDec.raw).toMatch(/^[0-9a-f-]{36}$/);

      const skillDraftId = randomUUID();
      const createSkill = await webCommand(baseUrl, csrf, "CreateSkillDraft", {
        projectId,
        aggregateId: skillDraftId,
        expectedRevision: 0,
        payload: {
          skill_id: "skill.asterive.conformite-legacy",
          scope_kind: "project",
          content:
            "## Objectif\nVérifier la conformité et préparer la transition V2.\n\n## Sortie attendue\nRapport synthétique vérifié.",
        },
      });
      expect(createSkill.status, createSkill.raw).toBe(200);
      const skillRev = createSkill.body.new_revision ?? 1;
      const valSkill = await webCommand(baseUrl, csrf, "ValidateSkill", {
        projectId,
        aggregateId: skillDraftId,
        expectedRevision: skillRev,
        payload: {},
      });
      expect(valSkill.status, valSkill.raw).toBe(200);
      const skillRevAfterVal = valSkill.body.new_revision ?? skillRev + 1;
      const pubSkill = await webCommand(baseUrl, csrf, "PublishSkillVersion", {
        projectId,
        aggregateId: skillDraftId,
        expectedRevision: skillRevAfterVal,
        payload: {
          discovery_receipt_id: discReceiptId,
        },
      });
      expect(pubSkill.status, pubSkill.raw).toBe(200);

      // === PHASE 3 : Client 3 (Web UI) ===
      context = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: {
          dir: `${process.cwd()}/test-results/demo-42`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        extraHTTPHeaders: launchTokenHeaders(launchToken),
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(page, DEMO_ID);

      await demo.announceChapter(
        1,
        "Connecteurs documentaires — fournisseur & scopes lisibles en français (0 secret)",
      );
      await demo.openApp(baseUrl);
      await expect(page.getByRole("combobox", { name: "Projet actif" })).toHaveValue(
        /Astérive Triple-Client INV-002/i,
        { timeout: 15_000 },
      );

      await demo.goToSpace("connectors");
      const connPanel = page.locator("#space-panel-connectors");
      await connPanel.getByText("Ajouter un compte").click();
      await humanPause(page, 600);
      await connPanel.getByText("Options d’authentification").click();
      await humanPause(page, 500);
      await connPanel
        .getByRole("button", { name: /Afficher les choix.*Ajouter une autorisation connue/i })
        .click();
      await page.getByRole("option", { name: /Lire les fichiers Drive/i }).click();
      await humanPause(page, 800);

      await demo.captureStep(
        1,
        "connectors-setup-french-scopes-zero-secret",
        "Connecteurs documentaires — sélection fournisseur & scopes lisibles en français (0 secret en clair)",
        { isThumbnail: true },
      );

      await demo.announceChapter(
        2,
        "Paramètres → Budgets & Capacité — plafond global 25,00 $US & Recharts",
      );
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: /Budgets & Capacité/i }).click();
      await humanPause(page, 700);
      const budgetInput = page.getByLabel("Nouveau plafond en USD");
      await expect(budgetInput).toBeVisible({ timeout: 15_000 });
      await budgetInput.fill("25.00");
      await humanPause(page, 600);
      await page.getByRole("button", { name: "Enregistrer le budget" }).click();
      await expect(page.getByTestId("settings-budget-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        {
          timeout: 15_000,
        },
      );
      await humanPause(page, 900);

      await demo.captureStep(
        2,
        "settings-global-usd-budget-and-recharts",
        "Paramètres → Budgets & Capacité — plafond global 25,00 $US enregistré & jauge 5/50",
      );

      await demo.announceChapter(
        3,
        "Atelier Compétences — cycle complet DeprecateSkillVersion -> RevokeSkillVersion -> CreateRoleDraft",
      );
      await demo.goToSpace("skills");
      const studioPanel = page.locator("#space-panel-skills");
      await expect(studioPanel.getByText("skill.asterive.conformite-legacy").first()).toBeVisible({
        timeout: 15_000,
      });

      const manageSummary = studioPanel
        .locator("summary", { hasText: /Gérer skill\.asterive\.conformite-legacy/i })
        .first();
      await manageSummary.click();
      await humanPause(page, 500);

      await studioPanel.getByRole("button", { name: "Déprécier la version" }).click();
      await expect(studioPanel.getByTestId("studio-command-feedback")).toContainText(
        /Action terminée/i,
        { timeout: 15_000 },
      );
      await expect(studioPanel.getByText(/Déprécié/i).first()).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 800);

      await demo.captureStep(
        3,
        "studio-skill-deprecated-live",
        "Atelier Compétences — version dépréciée en direct (DeprecateSkillVersion)",
      );

      const revokeBtn = studioPanel.getByRole("button", { name: "Révoquer la version" });
      if (!(await revokeBtn.isVisible().catch(() => false))) {
        await studioPanel
          .locator("summary", { hasText: /Gérer skill\.asterive\.conformite-legacy/i })
          .first()
          .click();
        await humanPause(page, 400);
      }
      await revokeBtn.click();
      await expect(studioPanel.getByTestId("studio-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await expect(studioPanel.getByText(/Révoqué/i).first()).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 700);

      await studioPanel.locator("summary", { hasText: "Nouveau rôle" }).click();
      const roleNameCombo = studioPanel.getByRole("combobox", { name: "Nom du rôle" });
      await roleNameCombo.fill("role.asterive.auditeur-inv002");
      await roleNameCombo.press("Escape");
      await studioPanel.getByRole("button", { name: "Créer le brouillon de rôle" }).click();
      await expect(studioPanel.getByTestId("studio-command-feedback")).toContainText(
        /Action terminée/i,
        { timeout: 15_000 },
      );
      await humanPause(page, 700);

      await demo.announceChapter(4, "Persistance F5 & cohérence triple-client SQLite v36");
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("skills");
      await expect(
        page.locator("#space-panel-skills").getByText("role.asterive.auditeur-inv002").first(),
      ).toBeVisible({ timeout: 15_000 });
      await expect(
        page
          .locator("#space-panel-skills")
          .getByText(/Révoqué/i)
          .first(),
      ).toBeVisible({
        timeout: 15_000,
      });
      await humanPause(page, 800);

      await demo.captureStep(
        4,
        "studio-skill-revoked-and-role-draft-after-f5",
        "Persistance F5 — compétence révoquée & brouillon de rôle créés sur le même daemon CLI/TUI/Web",
      );

      const storeProbe = probeSqliteDataDir(dataDir);
      expect(storeProbe.user_version).toBe(36);
      expect(storeProbe.integrity_ok).toBe(true);
      expect(storeProbe.replay_workers_active).toBe(0);
      expect(storeProbe.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "triple-client-inv002-ed25519-connectors-budgets",
        {
          ed25519_supply_chain: {
            valid_signed_v1_9_0_exit: updValid.status,
            single_bit_tamper_rejected: updTampered.status !== 0,
            downgrade_v0_9_0_rejected: updDowngrade.status !== 0,
            beta_on_stable_channel_rejected: updBetaOnStable.status !== 0,
          },
          triple_client_inv002: {
            cli_project_id: projectId,
            tui_pty_output: tuiProbeOut.trim(),
            daemon_healthy_after_tui_quit: cliHealthAfterTui.status === 0,
          },
          global_usd_budget_saved: "25.00",
          skill_lifecycle: ["published", "deprecated", "revoked_persisted_f5"],
          role_draft_created: "role.asterive.auditeur-inv002",
          sqlite_metrics: storeProbe,
        },
        true,
        "Parité triple-client CLI+TUI PTY+Web, supply-chain Ed25519 ADR-14, Connecteurs, Budgets USD & cycle Studio vérifiés",
      );

      await demo.finalize(context, {
        title:
          "42 — Triple-Client (CLI + TUI PTY + Web), Supply-Chain Ed25519, Connecteurs & Budgets",
        promise:
          "Preuve INV-002 (CLI + TUI Ratatui en PTY macOS réel + Web UI sur un unique unleashd), vérification cryptographique Ed25519 RFC 8785 (unleash update check valide/tamper/downgrade/canal), Connecteurs, plafond USD global Recharts & cycle Deprecate/Revoke Studio.",
        deploymentMode:
          "Triple-client natif (`unleash` CLI + `unleash tui` PTY + `unleash web serve` sur un seul `unleashd`)",
        authProfile: "Autorité locale unique (socket Unix `0600`) + Ed25519 RFC 8785",
        modelsUsed: [],
        specFile: `${DEMO_ID}.spec.ts`,
        liveRunMarker: marker,
        zeroCheatProof:
          "Vraie paire de clés Ed25519 générée à chaud, vrai `unleash tui` piloté dans un PTY macOS réel, vraies mutations CLI/Web sur un unique SQLite v36, 0 mock.",
      });
    } finally {
      if (context) {
        await context.close().catch(() => {});
      }
      await stopProcess(webProc);
      await stopProcess(daemonProc);
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
