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
const RUNTIME_IMAGE = "ovpt/unleash-runtime:local";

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
      { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"], timeout: 5_000 },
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
      timeout: 5_000,
    });
  } catch {
    // Container did not exist or already stopped.
  }
}

function startDockerLoopbackFixture(unleashdContainer: string, port: number): string {
  cleanupDockerSidecar(DOCKER_SIDECAR_NAME);

  const pythonScript = `
import http.server, json, urllib.parse
OLLAMA = ${JSON.stringify(OLLAMA_PAYLOAD)}
OPENAI = ${JSON.stringify(OPENAI_PAYLOAD)}
GEMINI = ${JSON.stringify(GEMINI_PAYLOAD)}
class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass
    def do_GET(self):
        parsed = urllib.parse.urlparse(self.path)
        qs = urllib.parse.parse_qs(parsed.query)
        if parsed.path == "/health":
            code, payload = 200, {"status": "ok"}
        elif parsed.path == "/api/tags":
            code, payload = 200, OLLAMA
        elif parsed.path in ("/v1/models", "/api/v1/models"):
            code, payload = 200, OPENAI
        elif parsed.path == "/v1beta/models":
            if "key" in qs:
                code, payload = 400, {"error": "query key forbidden"}
            else:
                code, payload = 200, GEMINI
        else:
            code, payload = 404, {"error": "not_found"}
        raw = json.dumps(payload).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)
server = http.server.ThreadingHTTPServer(("127.0.0.1", ${String(port)}), Handler)
server.serve_forever()
`.trim();

  execFileSync(
    "docker",
    [
      "run",
      "-d",
      "--rm",
      "--name",
      DOCKER_SIDECAR_NAME,
      "--network",
      `container:${unleashdContainer}`,
      "--user",
      "1000:1000",
      "--read-only",
      "--cap-drop",
      "ALL",
      "--security-opt",
      "no-new-privileges:true",
      "--pids-limit",
      "32",
      "--memory",
      "64m",
      "--entrypoint",
      "/usr/bin/python3",
      RUNTIME_IMAGE,
      "-c",
      pythonScript,
    ],
    { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"], timeout: 10_000 },
  );

  // Wait briefly until 127.0.0.1:<port>/health responds inside the shared loopback namespace.
  execFileSync(
    "docker",
    [
      "exec",
      DOCKER_SIDECAR_NAME,
      "/usr/bin/python3",
      "-c",
      `import time, urllib.request
for _ in range(30):
    try:
        with urllib.request.urlopen("http://127.0.0.1:${String(port)}/health", timeout=1) as r:
            if r.status == 200:
                raise SystemExit(0)
    except Exception:
        time.sleep(0.1)
raise SystemExit(1)`,
    ],
    { stdio: ["ignore", "ignore", "pipe"], timeout: 10_000 },
  );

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
  const unleashdContainer =
    process.env.UNLEASH_E2E_UNLEASHD_CONTAINER?.trim() || DEFAULT_UNLEASHD_CONTAINER;
  let daemonReachableBaseUrl = hostBaseUrl;
  let mode: FixtureModelServerHandle["mode"] = "host-loopback";
  let sidecarStarted = false;

  if (fixtureMode !== "host" && isDockerUnleashdNetworkNone(unleashdContainer)) {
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
