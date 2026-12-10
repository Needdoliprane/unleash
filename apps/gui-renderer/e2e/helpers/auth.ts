// SPDX-License-Identifier: Apache-2.0

import { randomUUID } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import type { Cookie, Page } from "@playwright/test";

export type HandoffUser = {
  readonly id: string;
  readonly username: string;
  readonly email: string;
  readonly password: string;
  readonly clientRoles: Readonly<Record<string, readonly string[]>>;
};

export type HandoffBundle = {
  readonly realm: string;
  readonly issuer: string;
  readonly testUsers: readonly HandoffUser[];
};

const DEFAULT_HANDOFF_PATH =
  "/Volumes/personal_folder/ovtp-ops/.state/clients/unleash/handoff.json";

const SECRET_PATTERNS: readonly RegExp[] = [
  /\bAIza[0-9A-Za-z_-]{20,}\b/g,
  /\bsk-[0-9A-Za-z_-]{16,}\b/g,
  /\bghp_[0-9A-Za-z]{20,}\b/g,
  /\beyJ[0-9A-Za-z_-]{10,}\.[0-9A-Za-z_-]{10,}\.[0-9A-Za-z_-]{10,}\b/g,
  /Bearer\s+[0-9A-Za-z._~+/=-]{12,}/gi,
  /-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----/g,
  /([?&](?:key|api_key|token|password|secret)=)[^&\s]+/gi,
];

function asRecord(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return null;
  }
  return value as Record<string, unknown>;
}

/**
 * Redacts credentials, tokens, cookies, and API keys from any diagnostic text.
 */
export function redactSecrets(input: string, extraSecrets: readonly string[] = []): string {
  let output = input;
  for (const secret of extraSecrets) {
    if (secret.length >= 6) {
      output = output.split(secret).join("[REDACTED]");
    }
  }
  for (const pattern of SECRET_PATTERNS) {
    output = output.replace(pattern, "[REDACTED]");
  }
  return output;
}

/**
 * Loads demo test accounts from ovtp-ops handoff.json without ever printing secrets.
 */
export function loadOvtpOpsHandoff(): HandoffBundle {
  const handoffPath = process.env.UNLEASH_E2E_HANDOFF_PATH?.trim() || DEFAULT_HANDOFF_PATH;
  if (!existsSync(handoffPath)) {
    throw new Error(
      `Fichier handoff ovtp-ops introuvable (${handoffPath}). Démarrez la stack ovtp-ops ou définissez UNLEASH_E2E_HANDOFF_PATH.`,
    );
  }
  const parsed: unknown = JSON.parse(readFileSync(handoffPath, "utf8"));
  const root = asRecord(parsed);
  if (!root || typeof root.realm !== "string" || typeof root.issuer !== "string") {
    throw new Error("Format handoff.json invalide (realm/issuer manquant).");
  }
  const rawUsers = Array.isArray(root.test_users) ? root.test_users : [];
  const testUsers: HandoffUser[] = [];
  for (const item of rawUsers) {
    const rec = asRecord(item);
    if (
      !rec ||
      typeof rec.id !== "string" ||
      typeof rec.username !== "string" ||
      typeof rec.email !== "string" ||
      typeof rec.password !== "string"
    ) {
      continue;
    }
    const rawRoles = asRecord(rec.clientRoles) ?? {};
    const clientRoles: Record<string, readonly string[]> = {};
    for (const [client, roles] of Object.entries(rawRoles)) {
      if (Array.isArray(roles)) {
        clientRoles[client] = roles.filter((r): r is string => typeof r === "string");
      }
    }
    testUsers.push({
      id: rec.id,
      username: rec.username,
      email: rec.email,
      password: rec.password,
      clientRoles,
    });
  }
  return {
    realm: root.realm,
    issuer: root.issuer,
    testUsers,
  };
}

export function getTestUser(username: "unleash-operator" | "unleash-viewer"): HandoffUser {
  const handoff = loadOvtpOpsHandoff();
  const user = handoff.testUsers.find((entry) => entry.username === username);
  if (!user) {
    throw new Error(`Compte de test introuvable dans handoff.json : ${username}`);
  }
  return user;
}

export function getBaseUrl(): string {
  return (
    process.env.UNLEASH_E2E_BASE_URL?.trim() || "https://unleash.ovpt.localhost:17432"
  ).replace(/\/+$/, "");
}

export type OidcLoginOptions = {
  /**
   * Forces a full interactive OIDC PKCE S256 round-trip instead of reusing the
   * in-memory `unleash-operator` session cookie (used by `01-auth-and-rbac.spec.ts`).
   */
  readonly freshLogin?: boolean;
};

/**
 * Process-local in-memory session cookies for `unleash-operator`.
 * Never written to disk, logs, or traces; avoids tripping `unleash-web`'s
 * `DEFAULT_OIDC_LOGIN_PER_MIN_PER_IP = 30` rate limit during repeated back-to-back runs.
 */
let cachedOperatorCookies: readonly Cookie[] | null = null;

export function clearCachedOperatorSession(): void {
  cachedOperatorCookies = null;
}

/**
 * Performs a real browser OIDC Authorization Code + PKCE S256 login against Keycloak 26.8.2.
 * For `unleash-operator` (when `freshLogin` is not set), reuses the in-memory authenticated
 * HttpOnly session cookie across specs `02..05` and falls back to full OIDC login automatically
 * if the session is absent or revoked.
 * Never uses `networkidle` because `/api/v1/events` SSE stays permanently open post-login.
 */
export async function loginViaOidc(
  page: Page,
  username: "unleash-operator" | "unleash-viewer",
  options: OidcLoginOptions = {},
): Promise<{ readonly user: HandoffUser; readonly callbackStatus: number | null }> {
  const user = getTestUser(username);
  const baseUrl = getBaseUrl();
  const forceFresh = options.freshLogin === true || username !== "unleash-operator";

  if (!forceFresh && cachedOperatorCookies !== null && cachedOperatorCookies.length > 0) {
    await page.context().addCookies(
      cachedOperatorCookies.map((cookie) => ({
        name: cookie.name,
        value: cookie.value,
        url: `${baseUrl}/`,
        httpOnly: cookie.httpOnly,
        secure: cookie.secure,
        sameSite: cookie.sameSite,
        ...(cookie.expires > 0 ? { expires: cookie.expires } : {}),
      })),
    );
  }

  await page.goto(`${baseUrl}/`, { waitUntil: "domcontentloaded" });

  // If already authenticated as operator (current context or valid in-memory cookie), skip SSO redirect.
  const navTab = page.locator("#space-tab-overview");
  const oidcButton = page.getByTestId("remote-auth-oidc-button");

  await Promise.race([
    navTab.waitFor({ state: "visible", timeout: 15_000 }).catch(() => undefined),
    oidcButton.waitFor({ state: "visible", timeout: 15_000 }).catch(() => undefined),
  ]);

  if (!forceFresh && (await navTab.isVisible())) {
    await waitForDaemonConnected(page);
    return { user, callbackStatus: 200 };
  }

  if (!forceFresh) {
    // Cached session expired or was revoked — clear and perform a fresh real OIDC login.
    cachedOperatorCookies = null;
  }

  await oidcButton.waitFor({ state: "visible", timeout: 15_000 });

  let callbackStatus: number | null = null;
  const onResponse = (response: { url(): string; status(): number }): void => {
    if (response.url().includes("/api/v1/auth/oidc/callback")) {
      callbackStatus = response.status();
    }
  };
  page.on("response", onResponse);

  try {
    await oidcButton.click();
    await page.waitForURL(/\/realms\/unleash\/protocol\/openid-connect\/auth/, {
      timeout: 20_000,
    });

    const usernameField = page.locator("#username");
    const passwordField = page.locator("#password");
    const submitBtn = page.locator("#kc-login");

    await usernameField.waitFor({ state: "visible", timeout: 15_000 });
    await usernameField.fill(user.username);
    // Fill password directly on the input without logging or echoing its value.
    await passwordField.fill(user.password);
    await submitBtn.click();

    if (username === "unleash-operator") {
      await page.waitForURL(new RegExp(`^${baseUrl.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}`), {
        timeout: 25_000,
      });
      await navTab.waitFor({ state: "visible", timeout: 25_000 });
      await waitForDaemonConnected(page);
      if (!forceFresh) {
        const sessionCookies = (await page.context().cookies(baseUrl)).filter(
          (c) => c.name === "__Host-unleash_session",
        );
        if (sessionCookies.length > 0) {
          cachedOperatorCookies = sessionCookies;
        }
      }
    } else {
      await page.waitForURL(/\/api\/v1\/auth\/oidc\/callback/, { timeout: 25_000 });
    }
  } finally {
    page.off("response", onResponse);
  }

  return { user, callbackStatus };
}

/**
 * Waits until the shell status badge indicates live connection to the backend daemon.
 */
export async function waitForDaemonConnected(page: Page, timeoutMs = 20_000): Promise<void> {
  const badge = page.getByTestId("connection-status-badge");
  await badge.waitFor({ state: "visible", timeout: timeoutMs });
  await page.waitForFunction(
    () => {
      const el = document.querySelector('[data-testid="connection-status-badge"]');
      const text = (el?.textContent ?? "").toLowerCase();
      return text.includes("connecté") && !text.includes("déconnecté");
    },
    undefined,
    { timeout: timeoutMs },
  );
}

export type AuthStatusResponse = {
  readonly auth_mode: string;
  readonly authenticated: boolean;
  readonly actor_label: string | null;
  readonly display_name?: string | null;
  readonly csrf_token: string | null;
  readonly remote_mode: boolean;
};

/**
 * Fetches `/api/v1/auth/status` using the page's real authenticated browser session cookies.
 */
export async function fetchPageAuthStatus(page: Page): Promise<AuthStatusResponse> {
  const baseUrl = getBaseUrl();
  const response = await page.request.get(`${baseUrl}/api/v1/auth/status`, {
    headers: { Accept: "application/json" },
  });
  if (!response.ok()) {
    throw new Error(`/api/v1/auth/status a répondu HTTP ${String(response.status())}`);
  }
  return (await response.json()) as AuthStatusResponse;
}

/**
 * Invokes a real authenticated query via the live browser cookie + CSRF token
 * (used strictly for E2E idempotency checks and post-test cleanup).
 */
export async function queryDaemonApi(
  page: Page,
  operation: string,
  payload: Record<string, unknown> = {},
  projectId: string | null = null,
): Promise<{ readonly status: number; readonly body: unknown }> {
  const baseUrl = getBaseUrl();
  const auth = await fetchPageAuthStatus(page);
  const headers: Record<string, string> = {
    Accept: "application/json",
    "Content-Type": "application/json",
    Origin: baseUrl,
  };
  if (auth.csrf_token) {
    headers["X-Unleash-CSRF"] = auth.csrf_token;
  }
  const response = await page.request.post(`${baseUrl}/api/v1/query/${operation}`, {
    headers,
    data: { project_id: projectId, payload },
  });
  let body: unknown = null;
  try {
    body = await response.json();
  } catch {
    body = await response.text();
  }
  return { status: response.status(), body };
}

/**
 * Invokes a real authenticated command via the live browser cookie + CSRF token
 * (used strictly for idempotent post-test cleanup such as revoking E2E-created profiles).
 */
export async function commandDaemonApi(
  page: Page,
  operation: string,
  aggregateId: string,
  expectedRevision: number,
  payload: Record<string, unknown>,
  projectId: string | null = null,
): Promise<{ readonly status: number; readonly body: unknown }> {
  const baseUrl = getBaseUrl();
  const auth = await fetchPageAuthStatus(page);
  const headers: Record<string, string> = {
    Accept: "application/json",
    "Content-Type": "application/json",
    Origin: baseUrl,
  };
  if (auth.csrf_token) {
    headers["X-Unleash-CSRF"] = auth.csrf_token;
  }
  const response = await page.request.post(`${baseUrl}/api/v1/command/${operation}`, {
    headers,
    data: {
      command_id: randomUUID(),
      project_id: projectId,
      aggregate_id: aggregateId,
      expected_revision: expectedRevision,
      payload,
    },
  });
  let body: unknown = null;
  try {
    body = await response.json();
  } catch {
    body = await response.text();
  }
  return { status: response.status(), body };
}
