// SPDX-License-Identifier: Apache-2.0

import { execFileSync } from "node:child_process";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";

export type FixtureModelCatalog = {
  readonly ollamaModels: readonly string[];
  readonly openAiModels: readonly string[];
  readonly geminiModels: readonly string[];
};

export const DEFAULT_FIXTURE_MODELS: FixtureModelCatalog = {
  ollamaModels: ["qwen2.5-coder:7b", "llama3.2:3b", "mistral:7b"],
  openAiModels: ["qwen2.5-coder-7b-instruct", "mistral-small-24b"],
  geminiModels: ["gemini-2.5-flash", "gemini-2.5-pro"],
};

const OLLAMA_PAYLOAD = {
  models: [
    {
      name: "qwen2.5-coder:7b",
      model: "qwen2.5-coder:7b",
      modified_at: "2026-12-09T10:00:00Z",
      size: 4_683_087_332,
      digest: "sha256:1111111111111111111111111111111111111111111111111111111111111111",
      details: {
        family: "qwen2",
        format: "gguf",
        parameter_size: "7.6B",
        quantization_level: "Q4_K_M",
      },
    },
    {
      name: "llama3.2:3b",
      model: "llama3.2:3b",
      modified_at: "2026-12-09T09:00:00Z",
      size: 2_019_393_189,
      digest: "sha256:2222222222222222222222222222222222222222222222222222222222222222",
      details: {
        family: "llama",
        format: "gguf",
        parameter_size: "3.2B",
        quantization_level: "Q4_K_M",
      },
    },
    {
      name: "mistral:7b",
      model: "mistral:7b",
      modified_at: "2026-12-09T08:00:00Z",
      size: 4_113_301_824,
      digest: "sha256:3333333333333333333333333333333333333333333333333333333333333333",
      details: {
        family: "mistral",
        format: "gguf",
        parameter_size: "7.2B",
        quantization_level: "Q4_0",
      },
    },
  ],
};

const OPENAI_PAYLOAD = {
  object: "list",
  data: [
    {
      id: "qwen2.5-coder-7b-instruct",
      object: "model",
      created: 1_765_200_000,
      owned_by: "unleash-local-fixture",
    },
    {
      id: "mistral-small-24b",
      object: "model",
      created: 1_765_200_100,
      owned_by: "unleash-local-fixture",
    },
  ],
};

const GEMINI_PAYLOAD = {
  models: [
    {
      name: "models/gemini-2.5-flash",
      displayName: "Gemini 2.5 Flash",
      supportedGenerationMethods: ["generateContent"],
    },
    {
      name: "models/gemini-2.5-pro",
      displayName: "Gemini 2.5 Pro",
      supportedGenerationMethods: ["generateContent"],
    },
  ],
};

const DOCKER_SIDECAR_NAME = "unleash-e2e-fixture-models";
const DEFAULT_UNLEASHD_CONTAINER = "unleash-ovtp-ops-unleashd-1";
// Pinned Nginx image already required locally by deploy/web/compose.ovtp-ops.yaml (pull_policy: never),
// so the loopback fixture sidecar stays 100% offline and never requires python3 in ovpt/unleash-runtime:local.
const FIXTURE_SIDECAR_IMAGE =
  "nginx:stable-alpine@sha256:caf4e1e032a20f9c3c5e28fc7f25ffd768ad8677b4975c54193075997b3a97e3";

export type FixtureModelServerHandle = {
  /** Loopback URL reachable from the host process (`http://127.0.0.1:<port>`). */
  readonly hostBaseUrl: string;
  /**
   * Loopback URL reachable from `unleashd` when executing real `TestProviderProfile(phase=Inventory)`.
   * Identical to `hostBaseUrl` for native host daemons, or the isolated `127.0.0.1:<port>` loopback
   * endpoint inside `unleashd`'s `network_mode: none` namespace for the Docker `unleash-ovtp-ops` stack.
   */
  readonly daemonReachableBaseUrl: string;
  readonly mode: "host-loopback" | "docker-unleashd-loopback" | "external";
  readonly catalog: FixtureModelCatalog;
  getHostRequestLog(): readonly { readonly method: string; readonly path: string }[];
  stop(): Promise<void>;
};

function handleRequest(
  req: IncomingMessage,
  res: ServerResponse,
  log: Array<{ readonly method: string; readonly path: string }>,
): void {
  const url = new URL(req.url ?? "/", "http://127.0.0.1");
  const pathname = url.pathname;
  log.push({ method: req.method ?? "GET", path: pathname });

  res.setHeader("Content-Type", "application/json; charset=utf-8");

  if (pathname === "/health") {
    res.statusCode = 200;
    res.end(JSON.stringify({ status: "ok" }));
    return;
  }

  if (pathname === "/api/tags") {
    res.statusCode = 200;
    res.end(JSON.stringify(OLLAMA_PAYLOAD));
    return;
  }

  if (pathname === "/v1/models" || pathname === "/api/v1/models") {
    res.statusCode = 200;
    res.end(JSON.stringify(OPENAI_PAYLOAD));
    return;
  }

  if (pathname === "/v1beta/models") {
    if (url.searchParams.has("key")) {
      res.statusCode = 400;
      res.end(JSON.stringify({ error: "Query-param ?key= is forbidden; use x-goog-api-key" }));
      return;
    }
    res.statusCode = 200;
    res.end(JSON.stringify(GEMINI_PAYLOAD));
    return;
  }

  res.statusCode = 404;
  res.end(JSON.stringify({ error: "not_found", path: pathname }));
}

function isDockerUnleashdNetworkNone(containerName: string): boolean {
  try {
    const out = execFileSync(
      "docker",
      ["inspect", "-f", "{{.State.Running}}:{{.HostConfig.NetworkMode}}", containerName],
      { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"], timeout: 60_000 },
    ).trim();
    return out === "true:none";
  } catch {
    return false;
  }
}

function cleanupDockerSidecar(containerName: string): void {
  try {
    execFileSync("docker", ["rm", "-f", containerName], {
      stdio: ["ignore", "ignore", "ignore"],
      timeout: 60_000,
    });
  } catch {
    // Container did not exist or already stopped.
  }
}

function startDockerLoopbackFixture(unleashdContainer: string, port: number): string {
  cleanupDockerSidecar(DOCKER_SIDECAR_NAME);

  const healthB64 = Buffer.from(JSON.stringify({ status: "ok" }), "utf8").toString("base64");
  const ollamaB64 = Buffer.from(JSON.stringify(OLLAMA_PAYLOAD), "utf8").toString("base64");
  const openaiB64 = Buffer.from(JSON.stringify(OPENAI_PAYLOAD), "utf8").toString("base64");
  const geminiB64 = Buffer.from(JSON.stringify(GEMINI_PAYLOAD), "utf8").toString("base64");
  const nginxConf = `
worker_processes 1;
pid /tmp/nginx.pid;
error_log /tmp/error.log warn;
events { worker_connections 64; }
http {
  access_log off;
  client_body_temp_path /tmp/body;
  proxy_temp_path /tmp/proxy;
  fastcgi_temp_path /tmp/fastcgi;
  uwsgi_temp_path /tmp/uwsgi;
  scgi_temp_path /tmp/scgi;
  default_type application/json;
  charset utf-8;
  server {
    listen 127.0.0.1:${String(port)};
    location = /health { alias /tmp/www/health.json; }
    location = /api/tags { alias /tmp/www/ollama.json; }
    location = /v1/models { alias /tmp/www/openai.json; }
    location = /api/v1/models { alias /tmp/www/openai.json; }
    location = /v1beta/models {
      if ($arg_key != "") { return 400 '{"error":"query key forbidden"}'; }
      alias /tmp/www/gemini.json;
    }
    location / { return 404 '{"error":"not_found"}'; }
  }
}
`.trim();
  const nginxConfB64 = Buffer.from(nginxConf, "utf8").toString("base64");

  const startScript = [
    "set -eu",
    "mkdir -p /tmp/www /tmp/body /tmp/proxy /tmp/fastcgi /tmp/uwsgi /tmp/scgi",
    `printf '%s' '${healthB64}' | base64 -d > /tmp/www/health.json`,
    `printf '%s' '${ollamaB64}' | base64 -d > /tmp/www/ollama.json`,
    `printf '%s' '${openaiB64}' | base64 -d > /tmp/www/openai.json`,
    `printf '%s' '${geminiB64}' | base64 -d > /tmp/www/gemini.json`,
    `printf '%s' '${nginxConfB64}' | base64 -d > /tmp/nginx.conf`,
    'exec nginx -c /tmp/nginx.conf -g "daemon off;"',
  ].join(" && ");

  execFileSync(
    "docker",
    [
      "run",
      "-d",
      "--rm",
      "--pull=never",
      "--name",
      DOCKER_SIDECAR_NAME,
      "--network",
      `container:${unleashdContainer}`,
      "--user",
      "101:101",
      "--read-only",
      "--tmpfs",
      "/tmp:size=4m,mode=1777",
      "--cap-drop",
      "ALL",
      "--security-opt",
      "no-new-privileges:true",
      "--pids-limit",
      "32",
      "--memory",
      "64m",
      "--entrypoint",
      "/bin/sh",
      FIXTURE_SIDECAR_IMAGE,
      "-c",
      startScript,
    ],
    { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"], timeout: 360_000 },
  );

  // Wait briefly until 127.0.0.1:<port>/health responds inside the shared loopback namespace.
  const probeScript = [
    "i=0",
    'while [ "$i" -lt 30 ]; do',
    `  if wget -q -T 1 -O /dev/null "http://127.0.0.1:${String(port)}/health" 2>/dev/null; then exit 0; fi`,
    "  sleep 0.1",
    "  i=$((i + 1))",
    "done",
    "exit 1",
  ].join("\n");

  execFileSync("docker", ["exec", DOCKER_SIDECAR_NAME, "/bin/sh", "-c", probeScript], {
    stdio: ["ignore", "ignore", "pipe"],
    timeout: 360_000,
  });

  return `http://127.0.0.1:${String(port)}`;
}

/**
 * Starts a local zero-cost fixture model inventory HTTP server (`/api/tags`, `/v1/models`, `/v1beta/models`)
 * bound strictly to `127.0.0.1` so Provider Setup Wizard + `ModelCombobox` run against real HTTP responses
 * without spending any paid API credits (`UNLEASH_LIVE_TESTS=0`).
 */
export async function startFixtureModelServer(): Promise<FixtureModelServerHandle> {
  const requestLog: Array<{ readonly method: string; readonly path: string }> = [];
  const server: Server = createServer((req, res) => {
    handleRequest(req, res, requestLog);
  });

  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      server.off("error", reject);
      resolve();
    });
  });

  const address = server.address();
  if (!address || typeof address === "string") {
    server.close();
    throw new Error("Impossible d'obtenir le port éphémère du serveur fixture modèles.");
  }

  const hostBaseUrl = `http://127.0.0.1:${String(address.port)}`;

  const explicitUrl = process.env.UNLEASH_E2E_FIXTURE_MODEL_URL?.trim();
  if (explicitUrl) {
    return {
      hostBaseUrl,
      daemonReachableBaseUrl: explicitUrl.replace(/\/+$/, ""),
      mode: "external",
      catalog: DEFAULT_FIXTURE_MODELS,
      getHostRequestLog: () => [...requestLog],
      async stop() {
        await new Promise<void>((resolve) => {
          server.close(() => {
            resolve();
          });
        });
      },
    };
  }

  const fixtureMode = process.env.UNLEASH_E2E_FIXTURE_MODE?.trim() ?? "auto";
  const targetBaseUrl =
    process.env.UNLEASH_E2E_BASE_URL?.trim() || "https://unleash.ovpt.localhost:17432";
  let targetHostname = "unleash.ovpt.localhost";
  let targetPort = "";
  try {
    const parsed = new URL(targetBaseUrl);
    targetHostname = parsed.hostname.toLowerCase();
    targetPort = parsed.port;
  } catch {
    targetHostname = "unleash.ovpt.localhost";
  }
  const explicitContainer = process.env.UNLEASH_E2E_UNLEASHD_CONTAINER?.trim();
  const inferredContainer =
    targetHostname === "unleash-a.ovpt.localhost" || targetPort === "17434"
      ? "unleash-ovtp-ops-tenants-unleashd-a-1"
      : targetHostname === "unleash-b.ovpt.localhost" || targetPort === "17435"
        ? "unleash-ovtp-ops-tenants-unleashd-b-1"
        : DEFAULT_UNLEASHD_CONTAINER;
  const unleashdContainer = explicitContainer || inferredContainer;
  const isOvptDockerTarget =
    Boolean(explicitContainer) ||
    targetHostname.endsWith(".ovpt.localhost") ||
    ((targetHostname === "localhost" || targetHostname === "127.0.0.1") &&
      (targetPort === "17432" || targetPort === "17434" || targetPort === "17435"));
  let daemonReachableBaseUrl = hostBaseUrl;
  let mode: FixtureModelServerHandle["mode"] = "host-loopback";
  let sidecarStarted = false;

  if (
    (fixtureMode === "docker" || (fixtureMode !== "host" && isOvptDockerTarget)) &&
    isDockerUnleashdNetworkNone(unleashdContainer)
  ) {
    // Choose a deterministic high loopback port inside unleashd's isolated network_mode=none netns.
    const dockerPort = 18_434;
    daemonReachableBaseUrl = startDockerLoopbackFixture(unleashdContainer, dockerPort);
    mode = "docker-unleashd-loopback";
    sidecarStarted = true;
  }

  return {
    hostBaseUrl,
    daemonReachableBaseUrl,
    mode,
    catalog: DEFAULT_FIXTURE_MODELS,
    getHostRequestLog: () => [...requestLog],
    async stop() {
      if (sidecarStarted) {
        cleanupDockerSidecar(DOCKER_SIDECAR_NAME);
      }
      await new Promise<void>((resolve) => {
        server.close(() => {
          resolve();
        });
      });
    },
  };
}
