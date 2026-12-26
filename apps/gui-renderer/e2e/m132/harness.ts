// SPDX-License-Identifier: Apache-2.0
/**
 * Harnais paramétré Mandat Actif 132 (Standard v3 · Preuve 5 couches · Zéro Mock).
 *
 * Paramétrage par environnement :
 *   OVPT_TARGET_ENV=dev|qa
 *   OVPT_TARGET_PROFILE=cloud|airgap
 *   OVPT_RUN_ID=<identifiant optionnel, sinon généré>
 *
 * Produit dans `<outputDir>/<scenarioSlug>/` :
 *   - demo.mp4 (1920x1080, h264 High, yuv420p, 30 fps, AAC 48 kHz, +faststart, vérifié ffprobe)
 *   - thumbnail.png (1920x1080)
 *   - chapters.txt (horodatages MM:SS réels)
 *   - steps/01-*.png .. steps/NN-*.png
 *   - e2e-trace-probes.json (preuves 5 couches)
 *   - network-audit.json (audit domaines strict — 0 externe en Airgap)
 *   - summary.md
 */

import { spawnSync } from "node:child_process";
import {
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
import { join, resolve } from "node:path";
import {
  expect,
  type Browser,
  type BrowserContext,
  type Page,
  type Response,
} from "@playwright/test";

export interface CampaignProfile {
  readonly campaign: "dev-cloud" | "qa-cloud" | "dev-airgap" | "qa-airgap";
  readonly env: "dev" | "qa";
  readonly profile: "cloud" | "airgap";
  readonly kubeContext: "dev" | "qa";
  readonly namespace: string;
  readonly aifmNamespace: string;
  readonly aiGuardNamespace: string;
  readonly localLlmNamespace: string | null;
  readonly unleashUrl: string;
  readonly wsAiGuardUrl: string;
  readonly aiGuardUrl: string;
  readonly aifmUrl: string;
  readonly ssoUrl: string;
  readonly caCertPath: string;
  readonly handoffRoot: string;
  readonly outputDir: string;
  readonly localOnlyEnforced: boolean;
  readonly allowExternalNetwork: boolean;
  readonly allowDestructiveChaos: boolean;
  readonly expectedProviderModel: string;
}

export interface FiveLayerProbe {
  readonly action: string;
  readonly timestampUtc: string;
  readonly layer1_front: string;
  readonly layer2_backend_http_sse: Record<string, unknown>;
  readonly layer3_external_persistent: Record<string, unknown>;
  readonly layer4_ui_return: Record<string, unknown>;
  readonly layer5_persistence_f5_and_2nd_session: Record<string, unknown>;
}

export interface NetworkAuditEntry {
  readonly url: string;
  readonly hostname: string;
  readonly method: string;
  readonly resourceType: string;
  readonly status: number | null;
  readonly internalHomelab: boolean;
}

interface HandoffUser {
  readonly username: string;
  readonly password: string;
  readonly email?: string;
  readonly id?: string;
  readonly tenant_id?: string;
}

const SECRET_VALUES_IN_RAM = new Set<string>();
const SECRET_REGEX =
  /(sk-ant-[A-Za-z0-9_-]{12,}|sk-proj-[A-Za-z0-9_-]{12,}|sk-or-v1-[A-Za-z0-9_-]{12,}|BEGIN [A-Z ]+PRIVATE KEY|UNLEASH_DEV_[A-Z_]+=.{6,})/;

export function loadActiveProfile(): CampaignProfile {
  const env = (process.env.OVPT_TARGET_ENV ?? "dev").trim().toLowerCase();
  const profile = (process.env.OVPT_TARGET_PROFILE ?? "cloud").trim().toLowerCase();
  const key = `${env}-${profile}`;
  const jsonPath = resolve(process.cwd(), "e2e/env-profiles.json");
  const all = JSON.parse(readFileSync(jsonPath, "utf8")) as Record<string, CampaignProfile>;
  const match = all[key];
  if (!match) {
    throw new Error(
      `Profil introuvable pour OVPT_TARGET_ENV=${env} OVPT_TARGET_PROFILE=${profile} (clé=${key})`,
    );
  }
  return match;
}

export function getRunId(): string {
  const fromEnv = process.env.OVPT_RUN_ID?.trim();
  if (fromEnv && fromEnv.length > 0) return fromEnv;
  const now = new Date();
  const stamp = now
    .toISOString()
    .replace(/[-:TZ.]/g, "")
    .slice(0, 12);
  return `p2-unleash-${stamp}`;
}

export function loadHandoffUser(
  profile: CampaignProfile,
  client: "unleash" | "aifm" | "ai-guard",
  username: string,
): HandoffUser {
  const path = join(profile.handoffRoot, client, "handoff.json");
  const raw = JSON.parse(readFileSync(path, "utf8")) as { test_users?: HandoffUser[] };
  const user = (raw.test_users ?? []).find((u) => u.username === username);
  if (!user || !user.password) {
    throw new Error(`Utilisateur ${username} introuvable dans ${path}`);
  }
  SECRET_VALUES_IN_RAM.add(user.password);
  return user;
}

export function loadLocalDevEnvSecrets(): Record<string, string> {
  const envPaths = [
    "/Volumes/personal_folder/Unleash/.env",
    "/Volumes/personal_folder/ai-guard/.env",
    "/Volumes/personal_folder/ovtp-ops/.env",
  ];
  const out: Record<string, string> = {};
  for (const p of envPaths) {
    if (!existsSync(p)) continue;
    for (const line of readFileSync(p, "utf8").split(/\r?\n/)) {
      const trimmed = line.trim();
      if (!trimmed || trimmed.startsWith("#")) continue;
      const idx = trimmed.indexOf("=");
      if (idx <= 0) continue;
      const k = trimmed.slice(0, idx).trim();
      const v = trimmed
        .slice(idx + 1)
        .trim()
        .replace(/^["']|["']$/g, "");
      if (v.length > 0) {
        out[k] = v;
        if (v.length >= 10 && /(KEY|SECRET|TOKEN|PASSWORD|PASS|CREDENTIAL|AUTH)/i.test(k)) {
          SECRET_VALUES_IN_RAM.add(v);
        }
      }
    }
  }
  return out;
}

export function assertNoSecretLeak(text: string, contextLabel: string): void {
  if (SECRET_REGEX.test(text)) {
    throw new Error(`Fuite potentielle de secret (regex) détectée dans ${contextLabel}`);
  }
  for (const secret of SECRET_VALUES_IN_RAM) {
    if (secret.length >= 8 && text.includes(secret)) {
      throw new Error(`Fuite exacte de mot de passe/clé détectée dans ${contextLabel}`);
    }
  }
}

export function kubectlEnv(): NodeJS.ProcessEnv {
  return {
    ...process.env,
    KUBECONFIG: "/Users/louis/homelab-k8s/credentials/kubeconfig",
    PATH: `/Users/louis/homelab-k8s/bin:/opt/homebrew/bin:${process.env.PATH ?? ""}`,
  };
}

export function runKubectl(
  profile: CampaignProfile,
  args: string[],
  allowFail = false,
): { status: number; stdout: string; stderr: string } {
  const res = spawnSync("kubectl", ["--context", profile.kubeContext, ...args], {
    encoding: "utf8",
    env: kubectlEnv(),
    timeout: 60_000,
    maxBuffer: 32 * 1024 * 1024,
  });
  const status = res.status ?? 1;
  if (!allowFail && status !== 0) {
    throw new Error(
      `kubectl --context ${profile.kubeContext} ${args.join(" ")} failed (${String(status)}): ${res.stderr}`,
    );
  }
  return { status, stdout: res.stdout, stderr: res.stderr };
}

export function getUnleashPodName(profile: CampaignProfile): string {
  const res = runKubectl(profile, [
    "-n",
    profile.namespace,
    "get",
    "pods",
    "-l",
    "app.kubernetes.io/name=unleash,app.kubernetes.io/component=remote-web-ui",
    "--field-selector=status.phase=Running",
    "-o",
    "jsonpath={.items[0].metadata.name}",
  ]);
  const name = res.stdout.trim();
  if (!name) {
    throw new Error(`Aucun pod unleash trouvé dans ${profile.kubeContext}/${profile.namespace}`);
  }
  return name;
}

export function waitForPodRestartAndReady(profile: CampaignProfile, oldPod: string): string {
  runKubectl(profile, ["-n", profile.namespace, "delete", "pod", oldPod, "--wait=true"]);
  const deadline = Date.now() + 180_000;
  let newPod = "";
  while (Date.now() < deadline) {
    const res = runKubectl(
      profile,
      [
        "-n",
        profile.namespace,
        "get",
        "pods",
        "-l",
        "app.kubernetes.io/name=unleash",
        "--field-selector=status.phase=Running",
        "-o",
        "jsonpath={.items[0].metadata.name}",
      ],
      true,
    );
    const candidate = res.stdout.trim();
    if (candidate && candidate !== oldPod) {
      newPod = candidate;
      break;
    }
    spawnSync("python3", ["-c", "import time; time.sleep(2)"]);
  }
  if (!newPod) {
    throw new Error(`Nouveau pod unleash non démarré après suppression de ${oldPod}`);
  }
  runKubectl(profile, [
    "-n",
    profile.namespace,
    "wait",
    "--for=condition=Ready",
    `pod/${newPod}`,
    "--timeout=180s",
  ]);
  return newPod;
}

export function execUnleashOpQuery(
  profile: CampaignProfile,
  operation: string,
  extraArgs: string[] = [],
): Record<string, unknown> {
  const pod = getUnleashPodName(profile);
  const res = runKubectl(profile, [
    "-n",
    profile.namespace,
    "exec",
    pod,
    "-c",
    "unleashd",
    "--",
    "unleash",
    "--socket",
    "/run/unleash-rdv/rdv/daemon.sock",
    "op",
    "query",
    operation,
    ...extraArgs,
  ]);
  return JSON.parse(res.stdout) as Record<string, unknown>;
}

export function probeUnleashPodNdjsonAndEnv(profile: CampaignProfile): {
  pod: string;
  ndjsonLinesChecked: number;
  invalidJsonLines: number;
  secretHits: number;
  forbiddenEnvKeys: string[];
  sqliteFilesPresent: string[];
} {
  const pod = getUnleashPodName(profile);
  const logsRes = runKubectl(
    profile,
    ["-n", profile.namespace, "logs", pod, "--all-containers=true", "--tail=80"],
    true,
  );
  const lines = logsRes.stdout
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l.length > 0);
  let invalidJsonLines = 0;
  let secretHits = 0;
  for (const line of lines) {
    try {
      JSON.parse(line);
    } catch {
      invalidJsonLines += 1;
    }
    if (SECRET_REGEX.test(line)) secretHits += 1;
    for (const secret of SECRET_VALUES_IN_RAM) {
      if (secret.length >= 8 && line.includes(secret)) secretHits += 1;
    }
  }

  // Vérifier l'absence de secrets LLM dans l'env du pod et les fichiers SQLite (100% distroless,
  // RBH-004 : allowFail=false strict — zéro faux vert Zero-Secret !).
  const rtRes = runKubectl(
    profile,
    [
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
      "inspect-runtime",
      "--env-keys-only",
      "--list-dir",
      "/var/lib/unleash/data",
      "--list-dir",
      "/var/lib/unleash-persist",
    ],
    false,
  );
  const rtDoc = JSON.parse(rtRes.stdout) as {
    status?: string;
    env_keys?: string[];
    dir_listings?: Record<
      string,
      { exists?: boolean; entries?: Array<{ path?: string; type?: string }> }
    >;
  };
  if (rtDoc.status !== "ok" || !Array.isArray(rtDoc.env_keys) || rtDoc.env_keys.length === 0) {
    throw new Error(
      `inspect-runtime a retourné un payload invalide ou vide pour ${pod}: ${rtRes.stdout.slice(0, 240)}`,
    );
  }
  const forbiddenEnvKeys = rtDoc.env_keys.filter((k) =>
    /(OPENAI_API_KEY|ANTHROPIC_API_KEY|OPENROUTER_API_KEY|GEMINI_API_KEY|UNLEASH_DEV_)/i.test(k),
  );

  const listedEntries = [
    ...(rtDoc.dir_listings?.["/var/lib/unleash/data"]?.entries ?? []),
    ...(rtDoc.dir_listings?.["/var/lib/unleash-persist"]?.entries ?? []),
  ];
  const sqliteFilesPresent = listedEntries
    .map((e) => (e.path ?? "").split("/").pop() ?? "")
    .filter((s) => s.endsWith(".db") || s.endsWith(".sqlite") || s === "current");

  return {
    pod,
    ndjsonLinesChecked: lines.length,
    invalidJsonLines,
    secretHits,
    forbiddenEnvKeys,
    sqliteFilesPresent,
  };
}

export interface Cld059KeycloakProbe {
  readonly env: "dev" | "qa";
  readonly unleashRealm: {
    readonly updatePasswordEnabled: boolean;
    readonly verifyProfileEnabled: boolean;
    readonly unregisteredRequiredActions: readonly string[];
    readonly postLogoutRedirectUris: string;
    readonly postLogoutMatchesTarget: boolean;
  };
  readonly loaRealms: ReadonlyArray<{
    readonly realm: string;
    readonly updatePasswordEnabled: boolean;
    readonly verifyProfileEnabled: boolean;
    readonly configureTotpEnabled: boolean;
    readonly configureTotpDefault: boolean;
    readonly unregisteredRequiredActions: readonly string[];
  }>;
  readonly totpSelfEnrollBlocked: boolean;
  readonly totpProbeStatus: number;
}

export function verifyCld059Keycloak(profile: CampaignProfile): Cld059KeycloakProbe {
  const py = `
import json, ssl, socket, http.client, urllib.parse
from pathlib import Path

env = ${JSON.stringify(profile.env)}
target_origin = ${JSON.stringify(profile.unleashUrl)}
ingress_ip = "192.168.1.215" if env == "dev" else "192.168.1.230"
sso_host = f"sso.{env}.k8s.home.arpa"
sso_admin_host = f"sso-admin.{env}.k8s.home.arpa"
ca_file = Path.home() / "homelab-k8s" / "config" / env / "ca" / f"homelab-{env}-ca.crt"
state_dir = Path("/Volumes/personal_folder/ovtp-ops/.state") / f"k8s-{env}"

class SNIConn(http.client.HTTPSConnection):
    def __init__(self, ip, host, ctx):
        super().__init__(ip, 443, context=ctx, timeout=15)
        self._sni = host
    def connect(self):
        s = socket.create_connection((self.host, self.port), self.timeout)
        self.sock = self._context.wrap_socket(s, server_hostname=self._sni)

def req(host, path, method="GET", headers=None, body=None):
    ctx = ssl.create_default_context(cafile=str(ca_file))
    ctx.check_hostname = True
    ctx.verify_mode = ssl.CERT_REQUIRED
    c = SNIConn(ingress_ip, host, ctx)
    try:
        h = {"Host": host}
        if headers:
            h.update(headers)
        c.request(method, path, body=body, headers=h)
        r = c.getresponse()
        return r.status, dict(r.getheaders()), r.read()
    finally:
        c.close()

creds = json.loads((state_dir / "admin-credentials.json").read_text(encoding="utf-8"))
form = urllib.parse.urlencode({
    "client_id": "admin-cli",
    "username": creds["username"],
    "password": creds["password"],
    "grant_type": "password",
}).encode()
st, _, body = req(sso_admin_host, "/realms/master/protocol/openid-connect/token", "POST", {"Content-Type": "application/x-www-form-urlencoded"}, form)
assert st == 200, f"Keycloak admin token failed HTTP {st}"
tok = json.loads(body)["access_token"]
hdrs = {"Authorization": f"Bearer {tok}"}

def inspect_realm(realm):
    s1, _, b1 = req(sso_admin_host, f"/admin/realms/{realm}/authentication/required-actions", headers=hdrs)
    s2, _, b2 = req(sso_admin_host, f"/admin/realms/{realm}/authentication/unregistered-required-actions", headers=hdrs)
    assert s1 == 200 and s2 == 200, f"required-actions lookup failed for {realm}: {s1}/{s2}"
    ra = {x["alias"]: x for x in json.loads(b1)}
    unreg = [x.get("providerId", "") for x in json.loads(b2)]
    return ra, unreg

ra_u, unreg_u = inspect_realm("unleash")
s3, _, b3 = req(sso_admin_host, "/admin/realms/unleash/clients?clientId=unleash-web", headers=hdrs)
assert s3 == 200
u_attrs = (json.loads(b3)[0].get("attributes") or {})
post_logout = u_attrs.get("post.logout.redirect.uris", "")

loa_out = []
for rname in ("aifm", "hector"):
    ra_l, unreg_l = inspect_realm(rname)
    loa_out.append({
        "realm": rname,
        "updatePasswordEnabled": bool((ra_l.get("UPDATE_PASSWORD") or {}).get("enabled")),
        "verifyProfileEnabled": bool((ra_l.get("VERIFY_PROFILE") or {}).get("enabled")),
        "configureTotpEnabled": bool((ra_l.get("CONFIGURE_TOTP") or {}).get("enabled")),
        "configureTotpDefault": bool((ra_l.get("CONFIGURE_TOTP") or {}).get("defaultAction")),
        "unregisteredRequiredActions": unreg_l,
    })

# Verify live kc_action=CONFIGURE_TOTP cannot self-enrol on LoA 2 realm aifm
q = urllib.parse.urlencode({
    "client_id": "aifm-bff",
    "redirect_uri": f"https://aifm.{env}.k8s.home.arpa/api/v1/auth/callback",
    "response_type": "code",
    "scope": "openid",
    "kc_action": "CONFIGURE_TOTP",
})
st_totp, hdrs_totp, body_totp = req(sso_host, f"/realms/aifm/protocol/openid-connect/auth?{q}")
body_str = body_totp.decode("utf-8", errors="ignore").lower()
totp_blocked = ("totp-secret" not in body_str and "kc-totp-secret-key" not in body_str)

out = {
    "env": env,
    "unleashRealm": {
        "updatePasswordEnabled": bool((ra_u.get("UPDATE_PASSWORD") or {}).get("enabled")),
        "verifyProfileEnabled": bool((ra_u.get("VERIFY_PROFILE") or {}).get("enabled")),
        "unregisteredRequiredActions": unreg_u,
        "postLogoutRedirectUris": post_logout,
        "postLogoutMatchesTarget": f"{target_origin}/" in post_logout.split("##"),
    },
    "loaRealms": loa_out,
    "totpSelfEnrollBlocked": totp_blocked,
    "totpProbeStatus": st_totp,
}
print(json.dumps(out))
`;
  const res = spawnSync("python3", ["-c", py], {
    encoding: "utf8",
    env: kubectlEnv(),
    timeout: 45_000,
  });
  if (res.status !== 0) {
    throw new Error(`verifyCld059Keycloak failed (${String(res.status)}): ${res.stderr}`);
  }
  const parsed = JSON.parse(res.stdout.trim()) as Cld059KeycloakProbe;
  assertNoSecretLeak(JSON.stringify(parsed), "verifyCld059Keycloak");
  return parsed;
}

export interface VictoriaLogsExcerpt {
  readonly time: string;
  readonly namespace: string;
  readonly pod: string;
  readonly container: string;
  readonly requestId: string;
  readonly parentSpanId: string | null;
  readonly traceId: string | null;
  readonly message: string;
  readonly httpMethod: string | null;
  readonly httpPath: string | null;
  readonly httpStatus: number | null;
}

export interface VictoriaLogsCorrelationResult {
  readonly query: string;
  readonly env: "dev" | "qa";
  readonly queriedAtUtc: string;
  readonly totalHits: number;
  readonly hitsByNamespace: Record<string, number>;
  readonly hitsByPod: Record<string, number>;
  readonly secretLeaks: number;
  readonly excerpts: readonly VictoriaLogsExcerpt[];
}

export function queryVictoriaLogsWithRetry(
  profile: CampaignProfile,
  logsqlQuery: string,
  minHits = 1,
  timeoutSec = 25,
): VictoriaLogsCorrelationResult {
  const py = `
import json, os, re, socket, subprocess, time, urllib.parse, urllib.request
from datetime import datetime, timezone

ctx = ${JSON.stringify(profile.kubeContext)}
query = ${JSON.stringify(logsqlQuery)}
min_hits = int(${String(minHits)})
timeout_s = float(${String(timeoutSec)})

SECRET_PATTERNS = [
    re.compile(r"Bearer\\s+[A-Za-z0-9._\\-]{20,}"),
    re.compile(r"\\bsk-[A-Za-z0-9_\\-]{16,}"),
    re.compile(r"BEGIN (?:RSA |EC |OPENSSH |DSA )?PRIVATE KEY"),
    re.compile(r"\\beyJ[A-Za-z0-9_\\-]{10,}\\.eyJ[A-Za-z0-9_\\-]{10,}\\.[A-Za-z0-9_\\-]{10,}\\b"),
]

with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
    s.bind(("127.0.0.1", 0))
    port = int(s.getsockname()[1])

proc = subprocess.Popen(
    ["kubectl", "--context", ctx, "-n", "ovtp-logging", "port-forward", "svc/victoria-logs", f"{port}:9428"],
    stdout=subprocess.DEVNULL,
    stderr=subprocess.PIPE,
    text=True,
)
try:
    base = f"http://127.0.0.1:{port}"
    ready = False
    for _ in range(40):
        if proc.poll() is not None:
            raise RuntimeError(f"port-forward exited early: {(proc.stderr.read() if proc.stderr else '')[:300]}")
        try:
            with urllib.request.urlopen(f"{base}/health", timeout=2) as r:
                if r.status == 200:
                    ready = True
                    break
        except Exception:
            time.sleep(0.25)
    if not ready:
        raise RuntimeError("Timed out waiting for VictoriaLogs port-forward")

    deadline = time.monotonic() + timeout_s
    rows = []
    while True:
        qs = urllib.parse.urlencode({"query": query, "limit": "50"})
        with urllib.request.urlopen(f"{base}/select/logsql/query?{qs}", timeout=15) as r:
            raw = r.read().decode("utf-8")
        rows = [json.loads(line) for line in raw.splitlines() if line.strip()]
        if len(rows) >= min_hits or time.monotonic() >= deadline:
            break
        time.sleep(1.5)

    by_ns = {}
    by_pod = {}
    leaks = 0
    excerpts = []
    for row in rows:
        ns = str(row.get("namespace") or "")
        pod = str(row.get("pod") or "")
        ctr = str(row.get("container") or "")
        raw_line = str(row.get("raw_line") or "")
        by_ns[ns] = by_ns.get(ns, 0) + 1
        by_pod[pod] = by_pod.get(pod, 0) + 1
        blob = raw_line + "\\n" + str(row.get("_msg") or "")
        if any(p.search(blob) for p in SECRET_PATTERNS):
            leaks += 1
        parsed_raw = {}
        try:
            obj = json.loads(raw_line)
            if isinstance(obj, dict):
                parsed_raw = obj
        except Exception:
            pass
        if len(excerpts) < 12:
            excerpts.append({
                "time": str(row.get("_time") or ""),
                "namespace": ns,
                "pod": pod,
                "container": ctr,
                "requestId": str(row.get("request_id") or parsed_raw.get("request_id") or ""),
                "parentSpanId": parsed_raw.get("parent_span_id"),
                "traceId": parsed_raw.get("trace_id") or row.get("trace_id"),
                "message": str(parsed_raw.get("message") or parsed_raw.get("event") or row.get("_msg") or "")[:140],
                "httpMethod": parsed_raw.get("http_method"),
                "httpPath": str(parsed_raw.get("http_path"))[:120] if parsed_raw.get("http_path") else None,
                "httpStatus": parsed_raw.get("http_status"),
            })

    print(json.dumps({
        "query": query,
        "env": ctx,
        "queriedAtUtc": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z"),
        "totalHits": len(rows),
        "hitsByNamespace": by_ns,
        "hitsByPod": by_pod,
        "secretLeaks": leaks,
        "excerpts": excerpts,
    }))
finally:
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
`;
  const res = spawnSync("python3", ["-c", py], {
    encoding: "utf8",
    env: kubectlEnv(),
    timeout: (timeoutSec + 25) * 1000,
  });
  if (res.status !== 0) {
    throw new Error(`queryVictoriaLogsWithRetry failed (${String(res.status)}): ${res.stderr}`);
  }
  const parsed = JSON.parse(res.stdout.trim()) as VictoriaLogsCorrelationResult;
  assertNoSecretLeak(JSON.stringify(parsed), "queryVictoriaLogsWithRetry");
  return parsed;
}

export function verifyMp4Faststart(mp4Path: string): {
  moovOffset: number;
  mdatOffset: number;
  faststartOk: boolean;
} {
  const buf = readFileSync(mp4Path);
  let offset = 0;
  let moovOffset = -1;
  let mdatOffset = -1;
  while (offset + 8 <= buf.length) {
    const size32 = buf.readUInt32BE(offset);
    const kind = buf.subarray(offset + 4, offset + 8).toString("ascii");
    if (kind === "moov" && moovOffset < 0) moovOffset = offset;
    if (kind === "mdat" && mdatOffset < 0) mdatOffset = offset;
    let atomSize = size32;
    if (size32 === 1 && offset + 16 <= buf.length) {
      atomSize = Number(buf.readBigUInt64BE(offset + 8));
    } else if (size32 === 0) {
      break;
    }
    if (atomSize < 8) break;
    offset += atomSize;
  }
  return {
    moovOffset,
    mdatOffset,
    faststartOk: moovOffset >= 0 && mdatOffset >= 0 && moovOffset < mdatOffset,
  };
}

export function probeLocalLlmReady(profile: CampaignProfile): {
  replicas: number;
  readyReplicas: number;
  runningPods: number;
  readyContainers: string;
  podName: string;
} {
  const ns = profile.localLlmNamespace ?? "ovtp-local-llm";
  const depRes = runKubectl(profile, ["-n", ns, "get", "deploy", "local-llm", "-o", "json"]);
  const dep = JSON.parse(depRes.stdout) as {
    spec?: { replicas?: number };
    status?: { readyReplicas?: number };
  };
  const podRes = runKubectl(profile, [
    "-n",
    ns,
    "get",
    "pods",
    "-l",
    "app=local-llm",
    "-o",
    "json",
  ]);
  const pods =
    (
      JSON.parse(podRes.stdout) as {
        items?: Array<{
          metadata?: { name?: string };
          status?: { phase?: string; containerStatuses?: Array<{ ready?: boolean }> };
        }>;
      }
    ).items ?? [];
  const running = pods.filter((p) => p.status?.phase === "Running");
  const first = running[0];
  const cs = first?.status?.containerStatuses ?? [];
  const readyCount = cs.filter((c) => c.ready).length;
  return {
    replicas: dep.spec?.replicas ?? 0,
    readyReplicas: dep.status?.readyReplicas ?? 0,
    runningPods: running.length,
    readyContainers: `${String(readyCount)}/${String(cs.length)}`,
    podName: first?.metadata?.name ?? "",
  };
}

export async function injectCinemaCursorAndHalo(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const install = () => {
      if (document.getElementById("ovpt-m132-cursor")) return;
      const cursor = document.createElement("div");
      cursor.id = "ovpt-m132-cursor";
      Object.assign(cursor.style, {
        position: "fixed",
        top: "-40px",
        left: "-40px",
        width: "18px",
        height: "18px",
        borderRadius: "999px",
        background: "rgba(226, 244, 113, 0.88)",
        border: "2px solid #161714",
        pointerEvents: "none",
        zIndex: "2147483647",
        transform: "translate(-50%, -50%)",
        boxShadow: "0 0 0 2px rgba(255, 255, 255, 0.6)",
      });
      document.documentElement.appendChild(cursor);

      window.addEventListener(
        "mousemove",
        (e) => {
          cursor.style.left = `${String(e.clientX)}px`;
          cursor.style.top = `${String(e.clientY)}px`;
        },
        { passive: true },
      );
      window.addEventListener(
        "pointerdown",
        (e) => {
          cursor.style.left = `${String(e.clientX)}px`;
          cursor.style.top = `${String(e.clientY)}px`;
          const halo = document.createElement("div");
          Object.assign(halo.style, {
            position: "fixed",
            left: `${String(e.clientX)}px`,
            top: `${String(e.clientY)}px`,
            width: "44px",
            height: "44px",
            borderRadius: "999px",
            border: "3px solid #E2F471",
            background: "rgba(226, 244, 113, 0.24)",
            pointerEvents: "none",
            zIndex: "2147483646",
            transform: "translate(-50%, -50%) scale(0.45)",
          });
          document.documentElement.appendChild(halo);
          if (typeof halo.animate === "function") {
            halo.animate(
              [
                { opacity: 0.95, transform: "translate(-50%, -50%) scale(0.45)" },
                { opacity: 0, transform: "translate(-50%, -50%) scale(1.45)" },
              ],
              { duration: 520, easing: "ease-out", fill: "forwards" },
            );
          }
          window.setTimeout(() => {
            halo.remove();
          }, 560);
        },
        { passive: true },
      );
    };
    if (document.readyState === "loading") {
      window.addEventListener("DOMContentLoaded", install, { once: true });
    } else {
      install();
    }
  });
}

export async function humanPause(page: Page, ms = 1600): Promise<void> {
  await page.waitForTimeout(ms);
}

export async function loginViaKeycloak(
  page: Page,
  targetUrl: string,
  user: HandoffUser,
  options?: { readonly expectSuccess?: boolean; readonly oidcButtonTestId?: string },
): Promise<{ finalUrl: string; status: number | null }> {
  const expectSuccess = options?.expectSuccess ?? true;
  const resp = await page.goto(targetUrl, { waitUntil: "domcontentloaded", timeout: 45_000 });

  const ssoSelector = options?.oidcButtonTestId
    ? `[data-testid="${options.oidcButtonTestId}"]`
    : '[data-testid="remote-auth-oidc-button"], button:has-text("Se connecter avec SSO"), button:has-text("Se connecter"), a:has-text("Se connecter")';
  const usernameSelector = "#username, input[name='username']";
  const connectedSelector = ".app-shell, [data-testid='connection-status-badge']";

  // Attente événementielle déterministe (0 waitForTimeout, 0 garde silencieux isVisible().catch()) :
  // attend que le bouton SSO, le formulaire Keycloak ou le shell déjà connecté apparaisse.
  await page
    .locator(`${ssoSelector}, ${usernameSelector}, ${connectedSelector}`)
    .first()
    .waitFor({ state: "visible", timeout: 20_000 });

  const ssoButton = page.locator(ssoSelector).first();
  if ((await ssoButton.count()) > 0 && (await ssoButton.isVisible())) {
    await ssoButton.click();
    await page
      .locator(`${usernameSelector}, ${connectedSelector}`)
      .first()
      .waitFor({ state: "visible", timeout: 30_000 });
  }

  const usernameInput = page.locator(usernameSelector).first();
  if ((await usernameInput.count()) > 0 && (await usernameInput.isVisible())) {
    await usernameInput.fill(user.username);
    await page.locator("#password, input[name='password']").first().fill(user.password);
    const submitResPromise = page.waitForResponse(
      (r) => r.url().includes("/callback") || r.url().startsWith(targetUrl),
      { timeout: 30_000 },
    );
    await page.locator("#kc-login, button[type='submit'], input[type='submit']").first().click();
    const cbResp = await submitResPromise;
    await page.waitForLoadState("domcontentloaded", { timeout: 30_000 });
    if (!expectSuccess) {
      return { finalUrl: page.url(), status: cbResp.status() };
    }
  }

  if (expectSuccess) {
    await page.waitForLoadState("load", { timeout: 20_000 });
  }
  return { finalUrl: page.url(), status: resp?.status() ?? null };
}

export async function waitUnleashConnected(page: Page): Promise<void> {
  await expect(
    page.locator(".app-shell, [data-testid='connection-status-badge']").first(),
  ).toBeVisible({
    timeout: 30_000,
  });
  await expect(page.getByTestId("connection-status-badge")).toContainText(/connecté/i, {
    timeout: 30_000,
  });
}

export async function selectAndVerifyProjectInTopBar(
  page: Page,
  projectName: string,
): Promise<void> {
  const combo = page.getByRole("combobox", { name: "Projet actif" }).first();
  await expect(combo).toBeVisible({ timeout: 15_000 });
  if ((await combo.inputValue()).trim() === projectName) return;

  for (let attempt = 0; attempt < 3; attempt += 1) {
    const showBtn = page.getByRole("button", { name: "Afficher les choix Projet actif" }).first();
    if ((await showBtn.count()) > 0 && (await showBtn.isVisible())) {
      await showBtn.click();
    } else {
      await combo.click();
    }
    await combo.fill("");
    await combo.pressSequentially(projectName, { delay: 10 });
    const opt = page.getByRole("option", { name: projectName }).first();
    try {
      await opt.waitFor({ state: "visible", timeout: 5_000 });
      await opt.click();
      await expect(combo).toHaveValue(projectName, { timeout: 10_000 });
      return;
    } catch {
      await page.keyboard.press("Escape");
      const refreshBtn = page.getByRole("button", { name: /Actualiser la vue/i }).first();
      if ((await refreshBtn.count()) > 0 && (await refreshBtn.isVisible())) {
        const [refreshResp] = await Promise.all([
          page.waitForResponse((r) => r.url().includes("/api/v1/query/"), { timeout: 10_000 }),
          refreshBtn.click(),
        ]);
        expect(refreshResp.status()).toBeLessThan(500);
      }
    }
  }
  throw new Error(`Projet « ${projectName} » introuvable dans le sélecteur Projet actif`);
}

export async function navigateSpace(page: Page, spaceLabelRegex: RegExp): Promise<void> {
  const src = spaceLabelRegex.source.toLowerCase();
  const idMap: Array<[RegExp, string]> = [
    [/vue d|accueil|overview/, "overview"],
    [/param|settings/, "settings"],
    [/workflow/, "workflows"],
    [/discussion|chat/, "chat"],
    [/connaissance|knowledge/, "knowledge"],
    [/mission|conversation/, "conversations"],
    [/agent/, "agents"],
    [/activit|terminal/, "activity"],
    [/rapport|report/, "reports"],
    [/skill|studio/, "skills"],
    [/connect/, "connectors"],
    [/workspace|espace/, "workspaces"],
  ];
  const matched = idMap.find(([re]) => re.test(src));
  if (matched) {
    const spaceId = matched[1];
    const panel = page.locator(`#space-panel-${spaceId}`);
    if ((await panel.count()) === 0 || !(await panel.isVisible())) {
      const tab = page.locator(`#space-tab-${spaceId}`);
      await expect(tab).toBeVisible({ timeout: 15_000 });
      await tab.click();
      await expect(panel).toBeVisible({ timeout: 15_000 });
    }
    return;
  }
  const tab = page.getByRole("tab", { name: spaceLabelRegex }).first();
  await expect(tab).toBeVisible({ timeout: 15_000 });
  await tab.click();
  await expect(tab).toHaveAttribute("aria-selected", "true", { timeout: 15_000 });
}

export class M132ScenarioSession {
  readonly profile: CampaignProfile;
  readonly runId: string;
  readonly scenarioSlug: string;
  readonly scenarioDir: string;
  readonly stepsDir: string;
  readonly rawVideoDir: string;
  readonly startedAtMs: number;
  readonly chapters: Array<{ elapsedSec: number; title: string }> = [];
  readonly probes: FiveLayerProbe[] = [];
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

  constructor(profile: CampaignProfile, scenarioSlug: string) {
    this.profile = profile;
    this.runId = getRunId();
    this.scenarioSlug = scenarioSlug;
    this.scenarioDir = join(profile.outputDir, scenarioSlug);
    this.stepsDir = join(this.scenarioDir, "steps");
    this.rawVideoDir = join(this.scenarioDir, "_raw_video");
    this.startedAtMs = Date.now();
    rmSync(this.scenarioDir, { recursive: true, force: true });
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

  async openBrowserContext(browser: Browser): Promise<{ context: BrowserContext; page: Page }> {
    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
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
        // ignore unparseable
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
    // Vérifier qu'aucun secret ne figure dans le texte visible du DOM
    const bodyText = await p.evaluate(() => document.body.innerText).catch(() => "");
    assertNoSecretLeak(bodyText, `DOM step ${num}-${slug}`);
    return outPath;
  }

  recordProbe(probe: Omit<FiveLayerProbe, "timestampUtc">): void {
    const entry: FiveLayerProbe = {
      ...probe,
      timestampUtc: new Date().toISOString(),
    };
    const serialized = JSON.stringify(entry);
    assertNoSecretLeak(serialized, `probe ${probe.action}`);
    this.probes.push(entry);
  }

  async finalize(summaryNotes: readonly string[] = []): Promise<{
    mp4Path: string;
    ffprobe: Record<string, unknown>;
    externalHostViolations: string[];
  }> {
    // 1. Vérifier la durée minimale vidéo (au moins 16 s pour Standard v3)
    const elapsed = Date.now() - this.startedAtMs;
    if (elapsed < 16_500 && this.page) {
      await this.page.waitForTimeout(16_500 - elapsed);
    }

    // 2. Fermer contexte pour flusher le .webm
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
      throw new Error(`Aucun fichier vidéo .webm généré pour ${this.scenarioSlug}`);
    }

    // 3. Transcodage ffmpeg YouTube 1080p Standard v3 (h264 High, yuv420p, 30fps, AAC 48kHz, +faststart)
    const mp4Path = join(this.scenarioDir, "demo.mp4");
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
        "medium",
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        "-ar",
        "48000",
        "-movflags",
        "+faststart",
        mp4Path,
      ],
      { encoding: "utf8", timeout: 180_000 },
    );
    if (ff.status !== 0 || !existsSync(mp4Path)) {
      throw new Error(`ffmpeg transcode failed pour ${this.scenarioSlug}: ${ff.stderr}`);
    }
    // Supprimer immédiatement tout .webm brut
    rmSync(this.rawVideoDir, { recursive: true, force: true });
    for (const f of readdirSync(this.scenarioDir)) {
      if (f.endsWith(".webm")) unlinkSync(join(this.scenarioDir, f));
    }

    // 4. Contrôle ffprobe strict
    const probeRes = spawnSync(
      "ffprobe",
      ["-v", "error", "-print_format", "json", "-show_format", "-show_streams", mp4Path],
      { encoding: "utf8", timeout: 30_000 },
    );
    if (probeRes.status !== 0) {
      throw new Error(`ffprobe failed sur ${mp4Path}: ${probeRes.stderr}`);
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
        sample_rate?: string;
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
      durationSec < 12
    ) {
      throw new Error(
        `Contrôle ffprobe non conforme pour ${this.scenarioSlug}: ${JSON.stringify({ vStream, aStream, durationSec })}`,
      );
    }

    const faststart = verifyMp4Faststart(mp4Path);
    if (!faststart.faststartOk) {
      throw new Error(
        `Contrôle faststart (moov < mdat) échoué pour ${this.scenarioSlug}: ${JSON.stringify(faststart)}`,
      );
    }

    // 5. Thumbnail 1080p
    const thumbDest = join(this.scenarioDir, "thumbnail.png");
    if (this.thumbnailPath && existsSync(this.thumbnailPath)) {
      copyFileSync(this.thumbnailPath, thumbDest);
    }

    // 6. Chapitres YouTube MM:SS
    const chaptersLines = this.chapters.map((c, idx) => {
      const sec = idx === 0 ? 0 : c.elapsedSec;
      const mm = String(Math.floor(sec / 60)).padStart(2, "0");
      const ss = String(sec % 60).padStart(2, "0");
      return `${mm}:${ss} ${c.title}`;
    });
    writeFileSync(join(this.scenarioDir, "chapters.txt"), `${chaptersLines.join("\n")}\n`, "utf8");

    // 7. Network audit & vérification stricte Airgap (0 domaine externe)
    const uniqueHosts = Array.from(new Set(this.networkAudit.map((n) => n.hostname))).sort();
    const externalHostViolations = this.profile.allowExternalNetwork
      ? []
      : uniqueHosts.filter(
          (h) => !h.endsWith(".k8s.home.arpa") && h !== "localhost" && h !== "127.0.0.1",
        );

    const networkAuditJson = JSON.stringify(
      {
        campaign: this.profile.campaign,
        scenario: this.scenarioSlug,
        allowExternalNetwork: this.profile.allowExternalNetwork,
        totalRequests: this.networkAudit.length,
        uniqueHosts,
        externalHostViolations,
        requestsSample: this.networkAudit.slice(0, 200),
      },
      null,
      2,
    );
    assertNoSecretLeak(networkAuditJson, `network-audit.json ${this.scenarioSlug}`);
    writeFileSync(join(this.scenarioDir, "network-audit.json"), `${networkAuditJson}\n`, "utf8");

    // 8. Preuves 5 couches
    const traceJson = JSON.stringify(
      {
        campaign: this.profile.campaign,
        env: this.profile.env,
        profile: this.profile.profile,
        runId: this.runId,
        scenario: this.scenarioSlug,
        recordedAtUtc: new Date().toISOString(),
        video: {
          file: "demo.mp4",
          sizeBytes: statSync(mp4Path).size,
          durationSec,
          width: vStream.width,
          height: vStream.height,
          codec: vStream.codec_name,
          pixFmt: vStream.pix_fmt,
          audioCodec: aStream.codec_name,
          faststartMoovBeforeMdat: faststart.faststartOk,
          moovOffset: faststart.moovOffset,
          mdatOffset: faststart.mdatOffset,
        },
        consoleErrors: this.consoleErrors,
        pageErrors: this.pageErrors,
        unexpectedHttpErrors: this.unexpectedHttpErrors,
        apiResponseCount: this.apiResponses.length,
        probes: this.probes,
      },
      null,
      2,
    );
    assertNoSecretLeak(traceJson, `e2e-trace-probes.json ${this.scenarioSlug}`);
    writeFileSync(join(this.scenarioDir, "e2e-trace-probes.json"), `${traceJson}\n`, "utf8");

    // 9. Summary Markdown
    const summaryMd = [
      `# ${this.scenarioSlug} — Campagne \`${this.profile.campaign}\``,
      "",
      `- **Campagne** : \`${this.profile.campaign}\` (\`${this.profile.unleashUrl}\`)`,
      `- **Run ID** : \`${this.runId}\``,
      `- **Vidéo 1080p** : \`demo.mp4\` (${durationSec.toFixed(1)} s · ${String(vStream.width)}×${String(vStream.height)} · ${vStream.codec_name}/${vStream.pix_fmt} + ${aStream.codec_name})`,
      `- **Preuves 5 couches** : ${String(this.probes.length)} action(s) consignée(s) dans \`e2e-trace-probes.json\``,
      `- **Audit réseau** : ${String(uniqueHosts.length)} hôte(s) (\`${uniqueHosts.join(", ")}\`), violations externes Airgap = ${String(externalHostViolations.length)}`,
      `- **Erreurs front inattendues** : console=${String(this.consoleErrors.length)}, pageerror=${String(this.pageErrors.length)}, http=${String(this.unexpectedHttpErrors.length)}`,
      "",
      "## Points vérifiés",
      ...summaryNotes.map((n) => `- ${n}`),
      "",
      "## Chapitres",
      ...chaptersLines.map((l) => `- ${l}`),
      "",
    ].join("\n");
    assertNoSecretLeak(summaryMd, `summary.md ${this.scenarioSlug}`);
    writeFileSync(join(this.scenarioDir, "summary.md"), summaryMd, "utf8");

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

    return { mp4Path, ffprobe, externalHostViolations };
  }
}
