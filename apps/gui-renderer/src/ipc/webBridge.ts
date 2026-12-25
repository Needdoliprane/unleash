// SPDX-License-Identifier: Apache-2.0

import { assertExposedGuiOperation, sanitizeHttpUrl } from "./tauriBridge";
import type {
  CommandReceipt,
  EventCursor,
  GuiCommandInput,
  GuiErrorPayload,
  GuiQueryInput,
  GuiStreamNotification,
  GuiSubscribeInput,
  MarkdownDocumentAst,
  OperationName,
  QueryResponse,
  StreamSubscription,
  TransportAdapter,
} from "./types";

export type WebAuthMode =
  "none" | "one_time_code" | "password" | "oidc" | "trusted_proxy" | "persistent_confined_ui";

export type WebCapabilities = {
  readonly secret_write_only: boolean;
  readonly remote_oauth: boolean;
  readonly local_only_enforced?: boolean;
  readonly openrouter_free_only?: boolean;
};

export type DataWorkspaceScopeStatus = {
  readonly workspace_id: string | null;
  readonly slug: string;
  readonly label: string;
  readonly allow_public_workspace_read: boolean;
  readonly confined: boolean;
  readonly authorized_workspaces: readonly string[];
};

export type PersistentWorkspaceStatus = {
  readonly workspace_id: string;
  readonly tenant_id: string;
  readonly label: string;
  readonly return_url: string | null;
  readonly guardport_mode: string;
  readonly c14_relay_configured: boolean;
  readonly model_profile_id: string | null;
  readonly allow_local_api_keys: boolean;
  readonly data_workspace_id?: string | null;
  readonly data_workspace_slug?: string | null;
  readonly data_workspace_label?: string | null;
  readonly allow_public_workspace_read?: boolean;
};

export type WebAuthStatus = {
  readonly auth_mode: WebAuthMode;
  readonly authenticated: boolean;
  readonly actor_label: string | null;
  readonly display_name?: string | null;
  readonly read_only?: boolean;
  readonly csrf_token: string | null;
  readonly unauthenticated_remote_warning: boolean;
  readonly remote_mode: boolean;
  readonly secure_context_required_for_clipboard: boolean;
  readonly capabilities: WebCapabilities;
  readonly persistent_workspace?: PersistentWorkspaceStatus | null;
  readonly scribe_public_url?: string | null;
  readonly data_workspace_scope?: DataWorkspaceScopeStatus | null;
};

export type WebLogoutRevocationPropagation =
  "local_only" | "confirmed" | "pending_propagation" | "failed" | "unconfirmed";

export type WebLogoutResult = {
  readonly logged_out: boolean;
  readonly end_session_url: string | null;
  readonly revocation_propagation: WebLogoutRevocationPropagation;
};

export type WebLoginPayload =
  { readonly username: string; readonly password: string } | { readonly code: string };

export type WebTransportError = Error & {
  readonly code?: string;
  readonly reason_code?: string | null;
  readonly retry_class?: string;
  readonly status?: number;
};

export type SseFrame = {
  readonly id: string | null;
  readonly hasId: boolean;
  readonly event: string | null;
  readonly data: string;
};

export type SseParser = {
  feed(chunk: Uint8Array | string): void;
  flush(): void;
};

export type ReconnectTimerHandle = number | ReturnType<typeof setTimeout>;

export type WebTransportOptions = {
  readonly baseUrl?: string;
  readonly fetchImpl?: typeof fetch;
  readonly getCsrfToken?: () => string | null;
  readonly onAuthRequired?: () => void;
  readonly reconnectDelaysMs?: readonly number[];
  readonly scheduleReconnect?: (fn: () => void, delayMs: number) => ReconnectTimerHandle;
  readonly cancelReconnect?: (handle: ReconnectTimerHandle) => void;
  /** OPUS-024 : jeton explicite (tests) ; sinon lu une fois dans `#unleash_launch=`. */
  readonly launchToken?: string | null;
};

const LAUNCH_FRAGMENT_KEY = "unleash_launch";
const LAUNCH_TOKEN_RE = /^[A-Za-z0-9_-]{43}$/;

/** OPUS-024 : extrait puis efface de l'URL le jeton de lancement du mode none loopback. */
export function consumeLaunchTokenFromLocation(
  loc: Pick<Location, "hash" | "pathname" | "search"> | null = typeof window === "undefined"
    ? null
    : window.location,
  hist: Pick<History, "replaceState"> | null = typeof window === "undefined"
    ? null
    : window.history,
): string | null {
  if (!loc?.hash.startsWith("#")) {
    return null;
  }
  const params = new URLSearchParams(loc.hash.slice(1));
  const token = params.get(LAUNCH_FRAGMENT_KEY);
  if (token === null) {
    return null;
  }
  params.delete(LAUNCH_FRAGMENT_KEY);
  const rest = params.toString();
  hist?.replaceState(null, "", `${loc.pathname}${loc.search}${rest ? `#${rest}` : ""}`);
  return LAUNCH_TOKEN_RE.test(token) ? token : null;
}

// Lu une seule fois par chargement de page : StrictMode (main.tsx) recrée l'adaptateur en dev.
let pageLaunchToken: string | null | undefined;
function pageLaunchTokenOnce(): string | null {
  pageLaunchToken ??= consumeLaunchTokenFromLocation();
  return pageLaunchToken;
}

export interface WebTransportAdapter extends TransportAdapter {
  setCsrfToken(token: string | null): void;
  getCsrfToken(): string | null;
  setActiveWorkspace?(slug: string | null): void;
  getActiveWorkspace?(): string | null;
  isSseConnected?(): boolean;
  onSseConnectionChange?(listener: (connected: boolean) => void): () => void;
  fetchAuthStatus(): Promise<WebAuthStatus | null>;
  login(payload: WebLoginPayload): Promise<WebAuthStatus>;
  logout(): Promise<WebLogoutResult>;
}

export const DEFAULT_SSE_RECONNECT_DELAYS_MS = [1000, 2000, 4000, 8000, 15000] as const;

const VALID_AUTH_MODES: ReadonlySet<string> = new Set<WebAuthMode>([
  "none",
  "one_time_code",
  "password",
  "oidc",
  "trusted_proxy",
  "persistent_confined_ui",
]);

const SAFE_WEB_BASE_PATH_RE = /^\/[A-Za-z0-9._~/-]*$/;

export function sanitizeWebBasePath(raw: string): string {
  const trimmed = raw.trim().replace(/\/+$/, "");
  if (trimmed.length === 0 || trimmed === "/") {
    return "";
  }
  if (!SAFE_WEB_BASE_PATH_RE.test(trimmed) || trimmed.includes("//") || trimmed.includes("..")) {
    return "";
  }
  return trimmed;
}

export function readWebBasePath(doc?: Document | null): string {
  const targetDoc = doc === undefined ? (typeof document !== "undefined" ? document : null) : doc;
  if (!targetDoc) {
    return "";
  }
  const meta = targetDoc.querySelector('meta[name="unleash-base-path"]');
  const content = meta?.getAttribute("content") ?? "";
  return sanitizeWebBasePath(content);
}

const ZERO_CURSOR: EventCursor = {
  stream_id: "",
  sequence: 0,
};

function asPlainObject(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return null;
  }
  return value as Record<string, unknown>;
}

export function sanitizeHttpsUrl(rawUrl: string): string | null {
  const safe = sanitizeHttpUrl(rawUrl);
  if (safe === null || !safe.startsWith("https://")) {
    return null;
  }
  return safe;
}

export function sanitizeScribePublicUrl(rawUrl: string): string | null {
  const safe = sanitizeHttpUrl(rawUrl);
  if (safe === null) {
    return null;
  }
  try {
    const parsed = new URL(safe);
    if (parsed.username || parsed.password || parsed.search || parsed.hash) {
      return null;
    }
    const isHttps = parsed.protocol === "https:";
    const isLoopbackHttp =
      parsed.protocol === "http:" &&
      (parsed.hostname === "127.0.0.1" ||
        parsed.hostname === "localhost" ||
        parsed.hostname === "[::1]");
    if (!isHttps && !isLoopbackHttp) {
      return null;
    }
    return parsed.toString().replace(/\/+$/, "");
  } catch {
    return null;
  }
}

const UUID_V4_LIKE_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export function formatReadableWorkspaceLabel(label?: string | null, slug?: string | null): string {
  const cleanLabel = typeof label === "string" ? label.trim() : "";
  if (cleanLabel.length > 0 && !UUID_V4_LIKE_RE.test(cleanLabel)) {
    return cleanLabel;
  }
  const cleanSlug = typeof slug === "string" ? slug.trim() : "";
  if (cleanSlug.length === 0 || UUID_V4_LIKE_RE.test(cleanSlug)) {
    return "Workspace actif";
  }
  if (cleanSlug.toLowerCase() === "public") {
    return "Commun";
  }
  const stripped = cleanSlug.replace(/^ws[-_]/i, "");
  const parts = stripped
    .split(/[-_]+/)
    .filter(Boolean)
    .map((part) =>
      part.length <= 3 && /^[a-z]+$/i.test(part)
        ? part.toUpperCase()
        : `${part.slice(0, 1).toUpperCase()}${part.slice(1)}`,
    );
  return parts.length > 0 ? parts.join(" ") : "Workspace actif";
}

export function formatWorkspaceScopeTooltip(
  scope: Pick<DataWorkspaceScopeStatus, "allow_public_workspace_read" | "confined">,
): string {
  if (scope.confined) {
    return scope.allow_public_workspace_read
      ? "Confiné à ce workspace (+ Commun en lecture)"
      : "Confiné à ce workspace uniquement";
  }
  return scope.allow_public_workspace_read
    ? "Périmètre actif (+ Commun en lecture)"
    : "Périmètre actif pour vos workflows";
}

export function parseWebAuthStatus(value: unknown): WebAuthStatus | null {
  const rec = asPlainObject(value);
  if (!rec) {
    return null;
  }
  const authMode = rec.auth_mode;
  if (typeof authMode !== "string" || !VALID_AUTH_MODES.has(authMode)) {
    return null;
  }
  if (typeof rec.authenticated !== "boolean") {
    return null;
  }
  if (rec.actor_label !== null && typeof rec.actor_label !== "string") {
    return null;
  }
  if (
    rec.display_name !== undefined &&
    rec.display_name !== null &&
    typeof rec.display_name !== "string"
  ) {
    return null;
  }
  if (rec.csrf_token !== null && typeof rec.csrf_token !== "string") {
    return null;
  }
  if (
    rec.unauthenticated_remote_warning !== undefined &&
    typeof rec.unauthenticated_remote_warning !== "boolean"
  ) {
    return null;
  }
  if (rec.remote_mode !== undefined && typeof rec.remote_mode !== "boolean") {
    return null;
  }
  if (
    rec.secure_context_required_for_clipboard !== undefined &&
    typeof rec.secure_context_required_for_clipboard !== "boolean"
  ) {
    return null;
  }
  const capabilities = asPlainObject(rec.capabilities);
  if (
    !capabilities ||
    typeof capabilities.secret_write_only !== "boolean" ||
    typeof capabilities.remote_oauth !== "boolean"
  ) {
    return null;
  }
  const displayName =
    typeof rec.display_name === "string" && rec.display_name.trim().length > 0
      ? rec.display_name.trim()
      : null;

  let persistentWorkspace: PersistentWorkspaceStatus | null | undefined;
  if (rec.persistent_workspace !== undefined) {
    if (rec.persistent_workspace === null) {
      persistentWorkspace = null;
    } else {
      const pw = asPlainObject(rec.persistent_workspace);
      if (
        !pw ||
        typeof pw.workspace_id !== "string" ||
        pw.workspace_id.trim().length === 0 ||
        typeof pw.tenant_id !== "string" ||
        pw.tenant_id.trim().length === 0 ||
        typeof pw.label !== "string" ||
        (pw.return_url !== undefined &&
          pw.return_url !== null &&
          typeof pw.return_url !== "string") ||
        typeof pw.guardport_mode !== "string" ||
        typeof pw.c14_relay_configured !== "boolean" ||
        (pw.model_profile_id !== undefined &&
          pw.model_profile_id !== null &&
          typeof pw.model_profile_id !== "string") ||
        typeof pw.allow_local_api_keys !== "boolean"
      ) {
        return null;
      }
      const trimmedLabel = pw.label.trim();
      const safeReturnUrl =
        typeof pw.return_url === "string" ? sanitizeHttpsUrl(pw.return_url) : null;
      const modelProfileId =
        typeof pw.model_profile_id === "string" && pw.model_profile_id.trim().length > 0
          ? pw.model_profile_id.trim()
          : null;
      const dataWorkspaceId =
        typeof pw.data_workspace_id === "string" && pw.data_workspace_id.trim().length > 0
          ? pw.data_workspace_id.trim()
          : null;
      const dataWorkspaceSlug =
        typeof pw.data_workspace_slug === "string" && pw.data_workspace_slug.trim().length > 0
          ? pw.data_workspace_slug.trim()
          : null;
      const dataWorkspaceLabel =
        typeof pw.data_workspace_label === "string" && pw.data_workspace_label.trim().length > 0
          ? pw.data_workspace_label.trim()
          : null;
      persistentWorkspace = {
        workspace_id: pw.workspace_id.trim(),
        tenant_id: pw.tenant_id.trim(),
        label: trimmedLabel,
        return_url: safeReturnUrl,
        guardport_mode: pw.guardport_mode.trim(),
        c14_relay_configured: pw.c14_relay_configured,
        model_profile_id: modelProfileId,
        allow_local_api_keys: pw.allow_local_api_keys,
        ...(dataWorkspaceId !== null ? { data_workspace_id: dataWorkspaceId } : {}),
        ...(dataWorkspaceSlug !== null ? { data_workspace_slug: dataWorkspaceSlug } : {}),
        ...(dataWorkspaceLabel !== null ? { data_workspace_label: dataWorkspaceLabel } : {}),
        ...(typeof pw.allow_public_workspace_read === "boolean"
          ? { allow_public_workspace_read: pw.allow_public_workspace_read }
          : {}),
      };
    }
  }

  let dataWorkspaceScope: DataWorkspaceScopeStatus | null | undefined;
  if (rec.data_workspace_scope !== undefined) {
    if (rec.data_workspace_scope === null) {
      dataWorkspaceScope = null;
    } else {
      const ws = asPlainObject(rec.data_workspace_scope);
      if (
        !ws ||
        typeof ws.slug !== "string" ||
        ws.slug.trim().length === 0 ||
        typeof ws.label !== "string" ||
        typeof ws.allow_public_workspace_read !== "boolean" ||
        typeof ws.confined !== "boolean"
      ) {
        return null;
      }
      const wsId =
        typeof ws.workspace_id === "string" && ws.workspace_id.trim().length > 0
          ? ws.workspace_id.trim()
          : null;
      const authorizedWorkspaces = Array.isArray(ws.authorized_workspaces)
        ? ws.authorized_workspaces
            .filter((item): item is string => typeof item === "string" && item.trim().length > 0)
            .map((item) => item.trim())
        : [];
      dataWorkspaceScope = {
        workspace_id: wsId,
        slug: ws.slug.trim(),
        label: formatReadableWorkspaceLabel(ws.label, ws.slug),
        allow_public_workspace_read: ws.allow_public_workspace_read,
        confined: ws.confined,
        authorized_workspaces: authorizedWorkspaces,
      };
    }
  }

  const scribePublicUrl =
    typeof rec.scribe_public_url === "string"
      ? sanitizeScribePublicUrl(rec.scribe_public_url)
      : null;

  return {
    auth_mode: authMode as WebAuthMode,
    authenticated: rec.authenticated,
    actor_label: rec.actor_label,
    ...(rec.display_name !== undefined ? { display_name: displayName } : {}),
    ...(typeof rec.read_only === "boolean" ? { read_only: rec.read_only } : {}),
    csrf_token: rec.csrf_token,
    unauthenticated_remote_warning: rec.unauthenticated_remote_warning ?? false,
    remote_mode: rec.remote_mode ?? false,
    secure_context_required_for_clipboard: rec.secure_context_required_for_clipboard ?? true,
    capabilities: {
      secret_write_only: capabilities.secret_write_only,
      remote_oauth: capabilities.remote_oauth,
      ...(typeof capabilities.local_only_enforced === "boolean"
        ? { local_only_enforced: capabilities.local_only_enforced }
        : {}),
      ...(typeof capabilities.openrouter_free_only === "boolean"
        ? { openrouter_free_only: capabilities.openrouter_free_only }
        : {}),
    },
    ...(persistentWorkspace !== undefined ? { persistent_workspace: persistentWorkspace } : {}),
    ...(scribePublicUrl !== null ? { scribe_public_url: scribePublicUrl } : {}),
    ...(dataWorkspaceScope !== undefined ? { data_workspace_scope: dataWorkspaceScope } : {}),
  };
}

const VALID_LOGOUT_PROPAGATION: ReadonlySet<string> = new Set<
  Exclude<WebLogoutRevocationPropagation, "unconfirmed">
>(["local_only", "confirmed", "pending_propagation", "failed"]);

export function parseWebLogoutResult(value: unknown): WebLogoutResult {
  const rec = asPlainObject(value);
  if (!rec) {
    return {
      logged_out: true,
      end_session_url: null,
      revocation_propagation: "unconfirmed",
    };
  }
  const rawPropagation = rec.revocation_propagation;
  const revocationPropagation: WebLogoutRevocationPropagation =
    typeof rawPropagation === "string" && VALID_LOGOUT_PROPAGATION.has(rawPropagation)
      ? (rawPropagation as Exclude<WebLogoutRevocationPropagation, "unconfirmed">)
      : "unconfirmed";
  return {
    logged_out: rec.logged_out !== false,
    end_session_url:
      typeof rec.end_session_url === "string" ? sanitizeHttpsUrl(rec.end_session_url) : null,
    revocation_propagation: revocationPropagation,
  };
}

function parseGuiErrorPayload(value: unknown): GuiErrorPayload | null {
  const rec = asPlainObject(value);
  if (!rec) {
    return null;
  }
  if (
    typeof rec.code !== "string" ||
    typeof rec.retry_class !== "string" ||
    typeof rec.message !== "string"
  ) {
    return null;
  }
  if (
    rec.reason_code !== undefined &&
    rec.reason_code !== null &&
    typeof rec.reason_code !== "string"
  ) {
    return null;
  }
  return {
    code: rec.code as GuiErrorPayload["code"],
    reason_code: (rec.reason_code ?? null) as GuiErrorPayload["reason_code"],
    retry_class: rec.retry_class as GuiErrorPayload["retry_class"],
    message: rec.message,
  };
}

function createServiceUnavailableError(): WebTransportError {
  return Object.assign(new Error("Service indisponible"), {
    code: "InternalFailure",
    retry_class: "after_backoff",
  });
}

function createCancelledError(): WebTransportError {
  return Object.assign(new Error("Requête annulée"), {
    code: "ClientCancelled",
    retry_class: "never",
  });
}

function createHttpError(
  status: number,
  payload: GuiErrorPayload | null,
  fallbackMessage: string,
): WebTransportError {
  const message =
    payload && payload.message.trim().length > 0 ? payload.message.trim() : fallbackMessage;
  return Object.assign(new Error(message), {
    code:
      payload?.code ?? (status === 401 || status === 403 ? "CapabilityDenied" : "InternalFailure"),
    reason_code: payload?.reason_code ?? null,
    retry_class:
      payload?.retry_class ?? (status === 429 || status >= 500 ? "after_backoff" : "never"),
    status,
  });
}

function defaultHttpErrorMessage(status: number): string {
  if (status === 401) {
    return "Authentification requise.";
  }
  if (status === 403) {
    return "Accès refusé par l'hôte Web.";
  }
  if (status === 429) {
    return "Trop de tentatives. Patientez quelques instants avant de réessayer.";
  }
  if (status >= 500) {
    return "Service indisponible";
  }
  return `Requête rejetée (HTTP ${String(status)}).`;
}

export function parseSseEventId(rawId: string): EventCursor | null {
  const trimmed = rawId.trim();
  const separator = trimmed.lastIndexOf(":");
  if (separator <= 0 || separator === trimmed.length - 1) {
    return null;
  }
  const streamId = trimmed.slice(0, separator);
  const seqRaw = trimmed.slice(separator + 1);
  if (!/^\d+$/.test(seqRaw)) {
    return null;
  }
  const sequence = Number.parseInt(seqRaw, 10);
  if (!Number.isSafeInteger(sequence) || sequence < 0) {
    return null;
  }
  return { stream_id: streamId, sequence };
}

export function formatEventCursorId(cursor: EventCursor): string {
  return `${cursor.stream_id}:${String(cursor.sequence)}`;
}

function parseEventCursor(value: unknown): EventCursor | null {
  const rec = asPlainObject(value);
  if (!rec) {
    return null;
  }
  if (
    typeof rec.stream_id !== "string" ||
    typeof rec.sequence !== "number" ||
    !Number.isSafeInteger(rec.sequence) ||
    rec.sequence < 0
  ) {
    return null;
  }
  return { stream_id: rec.stream_id, sequence: rec.sequence };
}

function parseGuiStreamNotification(value: unknown): GuiStreamNotification | null {
  const rec = asPlainObject(value);
  if (!rec || typeof rec.kind !== "string") {
    return null;
  }
  if (rec.kind === "snapshot_loaded") {
    const watermark = parseEventCursor(rec.watermark);
    if (!watermark) {
      return null;
    }
    const resyncReason = typeof rec.resync_reason === "string" ? rec.resync_reason : null;
    return {
      kind: "snapshot_loaded",
      watermark,
      snapshot: rec.snapshot ?? null,
      resync_reason: resyncReason,
    };
  }
  if (rec.kind === "events") {
    const cursor = parseEventCursor(rec.cursor);
    if (!cursor || !Array.isArray(rec.events)) {
      return null;
    }
    return {
      kind: "events",
      events: rec.events as Extract<GuiStreamNotification, { kind: "events" }>["events"],
      cursor,
    };
  }
  if (rec.kind === "disconnected") {
    return {
      kind: "disconnected",
      reason:
        typeof rec.reason === "string" && rec.reason.trim().length > 0
          ? rec.reason
          : "Flux d'événements interrompu par l'hôte.",
    };
  }
  return null;
}

/**
 * Parseur SSE incrémental conforme WHATWG :
 * - décodage UTF-8 en flux (`TextDecoder` avec `{ stream: true }`) pour caractères multi-octets coupés ;
 * - gestion des fins de ligne `\n`, `\r\n`, `\r` y compris `\r|\n` coupé entre deux chunks ;
 * - prise en charge des commentaires (`: keepalive`), champs `id:`, `event:`, `data:` multi-lignes.
 */
export function createSseParser(onFrame: (frame: SseFrame) => void): SseParser {
  const decoder = new TextDecoder("utf-8");
  let buffer = "";
  let dataLines: string[] = [];
  let eventName: string | null = null;
  let eventId: string | null = null;
  let frameHasId = false;
  let sawAnyChunk = false;

  const dispatchIfReady = (): void => {
    if (dataLines.length === 0) {
      eventName = null;
      frameHasId = false;
      return;
    }
    const frame: SseFrame = {
      id: eventId,
      hasId: frameHasId,
      event: eventName,
      data: dataLines.join("\n"),
    };
    dataLines = [];
    eventName = null;
    frameHasId = false;
    onFrame(frame);
  };

  const processLine = (line: string): void => {
    if (line === "") {
      dispatchIfReady();
      return;
    }
    if (line.startsWith(":")) {
      return;
    }
    const colonIdx = line.indexOf(":");
    const field = colonIdx === -1 ? line : line.slice(0, colonIdx);
    let value = colonIdx === -1 ? "" : line.slice(colonIdx + 1);
    if (value.startsWith(" ")) {
      value = value.slice(1);
    }
    if (field === "data") {
      dataLines.push(value);
    } else if (field === "id") {
      if (!value.includes("\0")) {
        eventId = value;
        frameHasId = true;
      }
    } else if (field === "event") {
      eventName = value;
    }
  };

  const consumeText = (text: string): void => {
    let incoming = text;
    if (!sawAnyChunk) {
      sawAnyChunk = true;
      if (incoming.startsWith("\uFEFF")) {
        incoming = incoming.slice(1);
      }
    }
    if (incoming.length === 0) {
      return;
    }
    buffer += incoming;

    let lineStart = 0;
    for (let i = 0; i < buffer.length; i += 1) {
      const ch = buffer[i];
      if (ch === "\n") {
        processLine(buffer.slice(lineStart, i));
        lineStart = i + 1;
      } else if (ch === "\r") {
        if (i + 1 < buffer.length) {
          processLine(buffer.slice(lineStart, i));
          if (buffer[i + 1] === "\n") {
            i += 1;
          }
          lineStart = i + 1;
        } else {
          // Conserve un '\r' final jusqu'au prochain chunk pour ne pas casser '\r\n'.
          break;
        }
      }
    }
    buffer = buffer.slice(lineStart);
  };

  return {
    feed(chunk: Uint8Array | string): void {
      if (typeof chunk === "string") {
        consumeText(chunk);
        return;
      }
      consumeText(decoder.decode(chunk, { stream: true }));
    },
    flush(): void {
      const tail = decoder.decode();
      if (tail.length > 0) {
        consumeText(tail);
      }
      if (buffer.endsWith("\r")) {
        processLine(buffer.slice(0, -1));
        buffer = "";
      }
    },
  };
}

function buildEventsUrl(
  baseUrl: string,
  request: GuiSubscribeInput,
  resumeCursor: EventCursor | null,
  activeWorkspaceSlug?: string | null,
): string {
  const params = new URLSearchParams();
  if (request.project_id !== null && request.project_id.length > 0) {
    params.set("project_id", request.project_id);
  }
  if (request.aggregate_id !== null && request.aggregate_id.length > 0) {
    params.set("aggregate_id", request.aggregate_id);
  }
  if (request.batch_limit !== null) {
    params.set("batch_limit", String(request.batch_limit));
  }
  if (resumeCursor !== null && resumeCursor.stream_id.length > 0) {
    params.set("stream_id", resumeCursor.stream_id);
    params.set("after_sequence", String(resumeCursor.sequence));
  }
  if (activeWorkspaceSlug && activeWorkspaceSlug.trim().length > 0) {
    params.set("workspace", activeWorkspaceSlug.trim());
  }
  const query = params.toString();
  return query.length > 0 ? `${baseUrl}/api/v1/events?${query}` : `${baseUrl}/api/v1/events`;
}

async function readErrorPayload(response: Response): Promise<GuiErrorPayload | null> {
  try {
    const raw: unknown = await response.json();
    return parseGuiErrorPayload(raw);
  } catch {
    return null;
  }
}

export function createWebTransportAdapter(options?: WebTransportOptions): WebTransportAdapter {
  const baseUrl = (options?.baseUrl ?? readWebBasePath()).replace(/\/+$/, "");
  const getFetch = (): typeof fetch | null => {
    if (options?.fetchImpl) {
      return options.fetchImpl;
    }
    return typeof globalThis.fetch === "function" ? globalThis.fetch.bind(globalThis) : null;
  };
  const reconnectDelays =
    options?.reconnectDelaysMs && options.reconnectDelaysMs.length > 0
      ? options.reconnectDelaysMs
      : DEFAULT_SSE_RECONNECT_DELAYS_MS;
  const scheduleTimer =
    options?.scheduleReconnect ??
    ((fn: () => void, delayMs: number): ReconnectTimerHandle => globalThis.setTimeout(fn, delayMs));
  const cancelTimer =
    options?.cancelReconnect ??
    ((handle: ReconnectTimerHandle): void => {
      globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>);
    });

  let storedCsrfToken: string | null = null;
  let readOnlySession = false;
  let activeWorkspaceSlug: string | null = null;
  let liveSseStreams = 0;
  const sseListeners = new Set<(connected: boolean) => void>();
  const notifySseState = (): void => {
    const connected = liveSseStreams > 0;
    for (const listener of sseListeners) {
      listener(connected);
    }
  };
  const launchToken =
    options?.launchToken !== undefined ? options.launchToken : pageLaunchTokenOnce();
  const resolveCsrfToken = (): string | null =>
    options?.getCsrfToken ? options.getCsrfToken() : storedCsrfToken;
  const pendingNonAuthControllers = new Set<AbortController>();
  const activeStreamCloses = new Set<() => void>();

  const buildHeaders = (extra?: Record<string, string>, includeCsrf = false): Headers => {
    const headers = new Headers(extra);
    if (includeCsrf) {
      const token = resolveCsrfToken();
      if (token !== null && token.length > 0) {
        headers.set("X-Unleash-CSRF", token);
      }
    }
    if (activeWorkspaceSlug !== null && activeWorkspaceSlug.length > 0) {
      headers.set("X-Unleash-Workspace", activeWorkspaceSlug);
    }
    return headers;
  };

  const requestJson = async <T>(
    path: string,
    init: {
      readonly method: "GET" | "POST";
      readonly body?: unknown;
      readonly includeCsrf?: boolean;
      readonly notifyOn401?: boolean;
    },
  ): Promise<T> => {
    const fetchFn = getFetch();
    if (!fetchFn) {
      throw createServiceUnavailableError();
    }
    const extraHeaders: Record<string, string> = {
      Accept: "application/json",
    };
    let serializedBody: string | undefined;
    if (init.body !== undefined) {
      extraHeaders["Content-Type"] = "application/json";
      serializedBody = JSON.stringify(init.body);
    }

    const trackAbort =
      path !== "/api/v1/auth/logout" &&
      path !== "/api/v1/auth/login" &&
      path !== "/api/v1/auth/status";
    const controller = trackAbort ? new AbortController() : null;
    if (controller !== null) {
      pendingNonAuthControllers.add(controller);
    }

    let response: Response;
    try {
      response = await fetchFn(`${baseUrl}${path}`, {
        method: init.method,
        credentials: "same-origin",
        headers: buildHeaders(extraHeaders, init.includeCsrf ?? false),
        ...(controller !== null ? { signal: controller.signal } : {}),
        ...(serializedBody !== undefined ? { body: serializedBody } : {}),
      });
    } catch {
      if (controller?.signal.aborted) {
        throw createCancelledError();
      }
      throw createServiceUnavailableError();
    } finally {
      if (controller !== null) {
        pendingNonAuthControllers.delete(controller);
      }
    }

    if (!response.ok) {
      const payload = await readErrorPayload(response);
      // Un Kill-Switch / pause sur le proxy AI-Guard renvoie HTTP 403/410 avec un corps
      // proxy sans `GuiErrorPayload` Unleash (`{"error":"forbidden","reason":"..."}`), y
      // compris sur `GetDaemonStatus` (toujours autorisé en lecture seule). À l'inverse,
      // les 403 métier Unleash (`CapabilityDenied` d'un viewer sur une commande ou
      // `ScopeDenied` sur un objet) portent un `GuiErrorPayload` structuré et ne ferment
      // pas la session.
      const isSessionRevoked =
        response.status === 401 ||
        response.status === 410 ||
        (response.status === 403 && (payload === null || path === "/api/v1/query/GetDaemonStatus"));
      if (isSessionRevoked && init.notifyOn401 !== false) {
        for (const closeStream of Array.from(activeStreamCloses)) {
          closeStream();
        }
        activeStreamCloses.clear();
        for (const pending of Array.from(pendingNonAuthControllers)) {
          pending.abort();
        }
        pendingNonAuthControllers.clear();
        options?.onAuthRequired?.();
      }
      throw createHttpError(response.status, payload, defaultHttpErrorMessage(response.status));
    }

    try {
      return (await response.json()) as T;
    } catch {
      throw createServiceUnavailableError();
    }
  };

  const adapter: WebTransportAdapter = {
    setCsrfToken(token: string | null): void {
      storedCsrfToken = token;
    },

    getCsrfToken(): string | null {
      return resolveCsrfToken();
    },

    setActiveWorkspace(slug: string | null): void {
      const clean = slug?.trim().toLowerCase() ?? "";
      activeWorkspaceSlug = clean.length > 0 ? clean : null;
    },

    getActiveWorkspace(): string | null {
      return activeWorkspaceSlug;
    },

    isSseConnected(): boolean {
      return liveSseStreams > 0;
    },

    onSseConnectionChange(listener: (connected: boolean) => void): () => void {
      sseListeners.add(listener);
      listener(liveSseStreams > 0);
      return () => {
        sseListeners.delete(listener);
      };
    },

    async fetchAuthStatus(): Promise<WebAuthStatus | null> {
      const fetchFn = getFetch();
      if (!fetchFn) {
        return null;
      }
      let response: Response;
      try {
        const statusHeaders: Record<string, string> = { Accept: "application/json" };
        if (launchToken !== null) {
          statusHeaders.Authorization = `Bearer ${launchToken}`;
        }
        response = await fetchFn(`${baseUrl}/api/v1/auth/status`, {
          method: "GET",
          credentials: "same-origin",
          headers: buildHeaders(statusHeaders, false),
        });
      } catch {
        return null;
      }
      if (response.status !== 200) {
        return null;
      }
      try {
        const raw: unknown = await response.json();
        const parsed = parseWebAuthStatus(raw);
        if (parsed !== null) {
          storedCsrfToken = parsed.csrf_token;
          readOnlySession = parsed.read_only === true;
          const scope = parsed.data_workspace_scope;
          if (scope && scope.slug.trim().length > 0) {
            activeWorkspaceSlug = scope.slug.trim().toLowerCase();
          } else if (!parsed.authenticated) {
            activeWorkspaceSlug = null;
          }
        }
        return parsed;
      } catch {
        return null;
      }
    },

    async login(payload: WebLoginPayload): Promise<WebAuthStatus> {
      const raw = await requestJson<unknown>("/api/v1/auth/login", {
        method: "POST",
        body: payload,
        includeCsrf: true,
        notifyOn401: false,
      });
      const parsed = parseWebAuthStatus(raw);
      if (parsed === null) {
        throw createServiceUnavailableError();
      }
      storedCsrfToken = parsed.csrf_token;
      readOnlySession = parsed.read_only === true;
      const scope = parsed.data_workspace_scope;
      activeWorkspaceSlug =
        scope && scope.slug.trim().length > 0 ? scope.slug.trim().toLowerCase() : null;
      return parsed;
    },

    async logout(): Promise<WebLogoutResult> {
      // AUD-P5-UNLEASH-019 : appeler /api/v1/auth/logout AVANT de couper les flux SSE ;
      // en cas d'échec serveur (503/réseau), les flux temps réel restent vivants et l'erreur remonte.
      const raw = await requestJson<unknown>("/api/v1/auth/logout", {
        method: "POST",
        includeCsrf: true,
        notifyOn401: false,
      });
      for (const closeStream of Array.from(activeStreamCloses)) {
        closeStream();
      }
      activeStreamCloses.clear();
      for (const controller of Array.from(pendingNonAuthControllers)) {
        controller.abort();
      }
      pendingNonAuthControllers.clear();
      storedCsrfToken = null;
      activeWorkspaceSlug = null;
      return parseWebLogoutResult(raw);
    },

    async executeQuery(operation: OperationName, request: GuiQueryInput): Promise<QueryResponse> {
      assertExposedGuiOperation(operation);
      return requestJson<QueryResponse>(`/api/v1/query/${encodeURIComponent(operation)}`, {
        method: "POST",
        body: request,
        includeCsrf: true,
        notifyOn401: true,
      });
    },

    async submitCommand(
      operation: OperationName,
      request: GuiCommandInput,
    ): Promise<CommandReceipt> {
      assertExposedGuiOperation(operation);
      if (readOnlySession) {
        throw Object.assign(
          new Error("Session en lecture seule. La commande n’a pas été envoyée."),
          {
            code: "CapabilityDenied",
            retry_class: "never",
          },
        );
      }
      return requestJson<CommandReceipt>(`/api/v1/command/${encodeURIComponent(operation)}`, {
        method: "POST",
        body: request,
        includeCsrf: true,
        notifyOn401: true,
      });
    },

    async renderMarkdownAst(markdown: string): Promise<MarkdownDocumentAst> {
      return requestJson<MarkdownDocumentAst>("/api/v1/markdown", {
        method: "POST",
        body: { markdown },
        includeCsrf: true,
        notifyOn401: true,
      });
    },

    async listExposedOperations(): Promise<OperationName[]> {
      const result = await requestJson<unknown>("/api/v1/operations", {
        method: "GET",
        includeCsrf: false,
        notifyOn401: true,
      });
      if (!Array.isArray(result)) {
        throw createServiceUnavailableError();
      }
      return result.filter((entry): entry is OperationName => typeof entry === "string");
    },

    async subscribeEvents(
      request: GuiSubscribeInput,
      onNotification: (notification: GuiStreamNotification) => void,
    ): Promise<StreamSubscription> {
      assertExposedGuiOperation("SubscribeEvents");
      const fetchFn = getFetch();
      if (!fetchFn) {
        throw createServiceUnavailableError();
      }

      let closed = false;
      const isClosed = (): boolean => closed;
      let activeController: AbortController | null = null;
      let reconnectTimer: ReconnectTimerHandle | null = null;
      let reconnectAttempt = 0;
      let lastCursor: EventCursor | null = null;
      let lastEventId: string | null = null;
      let awaitingReconnectRecovery = false;
      let disconnectedNotified = false;
      let pendingDisconnectReason: string | null = null;
      let countedAsLive = false;
      const markLive = (live: boolean): void => {
        if (countedAsLive === live) {
          return;
        }
        countedAsLive = live;
        liveSseStreams = Math.max(0, liveSseStreams + (live ? 1 : -1));
        notifySseState();
      };

      const closeStream = (): void => {
        if (closed) {
          return;
        }
        closed = true;
        markLive(false);
        activeStreamCloses.delete(closeStream);
        if (reconnectTimer !== null) {
          cancelTimer(reconnectTimer);
          reconnectTimer = null;
        }
        if (activeController !== null) {
          activeController.abort();
          activeController = null;
        }
      };
      activeStreamCloses.add(closeStream);

      const openSseResponse = async (isReconnect: boolean): Promise<Response> => {
        if (isClosed()) {
          throw createCancelledError();
        }
        const controller = new AbortController();
        activeController = controller;

        const extraHeaders: Record<string, string> = {
          Accept: "text/event-stream",
          "Cache-Control": "no-cache",
        };
        if (isReconnect && lastEventId !== null && lastEventId.length > 0) {
          extraHeaders["Last-Event-ID"] = lastEventId;
        }
        const url = buildEventsUrl(
          baseUrl,
          request,
          isReconnect ? lastCursor : null,
          activeWorkspaceSlug,
        );

        let response: Response;
        try {
          response = await fetchFn(url, {
            method: "GET",
            credentials: "same-origin",
            headers: buildHeaders(extraHeaders, true),
            signal: controller.signal,
          });
        } catch {
          if (controller.signal.aborted || isClosed()) {
            throw createCancelledError();
          }
          throw createServiceUnavailableError();
        }

        if (!response.ok) {
          const payload = await readErrorPayload(response);
          if (
            (response.status === 401 || response.status === 403 || response.status === 410) &&
            !isClosed()
          ) {
            options?.onAuthRequired?.();
          }
          throw createHttpError(response.status, payload, defaultHttpErrorMessage(response.status));
        }
        return response;
      };

      const scheduleNextReconnect = (): void => {
        if (isClosed() || reconnectTimer !== null) {
          return;
        }
        const idx = Math.min(reconnectAttempt, reconnectDelays.length - 1);
        const delayMs = reconnectDelays[idx] ?? 15000;
        reconnectAttempt += 1;
        reconnectTimer = scheduleTimer(() => {
          reconnectTimer = null;
          if (isClosed()) {
            return;
          }
          void reconnectLoop();
        }, delayMs);
      };

      const consumeSseResponse = async (response: Response): Promise<void> => {
        markLive(true);
        let serverSentDisconnect = false;
        const didServerDisconnect = (): boolean => serverSentDisconnect;

        const parser = createSseParser((frame) => {
          if (isClosed()) {
            return;
          }
          let rawPayload: unknown;
          try {
            rawPayload = JSON.parse(frame.data);
          } catch {
            return;
          }
          const notification = parseGuiStreamNotification(rawPayload);
          if (notification === null) {
            return;
          }
          if (notification.kind === "disconnected") {
            serverSentDisconnect = true;
            disconnectedNotified = true;
            onNotification(notification);
            return;
          }
          const cursor =
            notification.kind === "snapshot_loaded" ? notification.watermark : notification.cursor;
          if (
            notification.kind === "events" &&
            lastCursor?.stream_id === cursor.stream_id &&
            cursor.sequence < lastCursor.sequence
          ) {
            return;
          }
          reconnectAttempt = 0;
          awaitingReconnectRecovery = false;
          disconnectedNotified = false;
          pendingDisconnectReason = null;
          lastCursor = cursor;
          lastEventId = cursor.stream_id.length > 0 ? formatEventCursorId(cursor) : null;
          onNotification(notification);
        });

        let disconnectReason = "Flux d'événements SSE interrompu.";
        try {
          if (response.body && typeof response.body.getReader === "function") {
            const reader = response.body.getReader();
            try {
              for (;;) {
                const { done, value } = await reader.read();
                if (isClosed()) {
                  await reader.cancel().catch(() => {});
                  return;
                }
                if (done) {
                  break;
                }
                parser.feed(value);
              }
            } finally {
              reader.releaseLock();
            }
          } else if (typeof response.text === "function") {
            const fullText = await response.text();
            if (isClosed()) {
              return;
            }
            parser.feed(fullText);
          }
          parser.flush();
        } catch (err) {
          if (isClosed()) {
            return;
          }
          if (err instanceof Error && err.message.trim().length > 0) {
            disconnectReason = `Flux SSE interrompu (${err.message}).`;
          }
        }

        if (isClosed()) {
          return;
        }
        markLive(false);
        if (!didServerDisconnect()) {
          if (awaitingReconnectRecovery) {
            if (!disconnectedNotified) {
              disconnectedNotified = true;
              onNotification({
                kind: "disconnected",
                reason: disconnectReason,
              });
            }
          } else {
            // Diffère la notification `disconnected` jusqu'à l'échec de la première tentative
            // de reconnexion afin de permettre une reprise transparente sur `EventCursor`.
            awaitingReconnectRecovery = true;
            pendingDisconnectReason = disconnectReason;
          }
        }
        scheduleNextReconnect();
      };

      const reconnectLoop = async (): Promise<void> => {
        if (isClosed()) {
          return;
        }
        try {
          const nextResponse = await openSseResponse(true);
          if (isClosed()) {
            activeController?.abort();
            return;
          }
          await consumeSseResponse(nextResponse);
        } catch (err) {
          if (isClosed()) {
            return;
          }
          const status =
            err instanceof Error && "status" in err && typeof err.status === "number"
              ? err.status
              : null;
          if (status === 401 || status === 403 || status === 410) {
            if (!disconnectedNotified) {
              disconnectedNotified = true;
              onNotification({
                kind: "disconnected",
                reason:
                  status === 401
                    ? "Session expirée — authentification requise."
                    : "Session révoquée ou accès fermé par le contrôleur de sécurité.",
              });
            }
            return;
          }
          if (!disconnectedNotified) {
            disconnectedNotified = true;
            onNotification({
              kind: "disconnected",
              reason: pendingDisconnectReason ?? "Flux d'événements SSE interrompu.",
            });
          }
          scheduleNextReconnect();
        }
      };

      let initialResponse: Response;
      try {
        initialResponse = await openSseResponse(false);
      } catch (err) {
        closeStream();
        throw err;
      }
      if (isClosed()) {
        closeStream();
        throw createCancelledError();
      }
      void consumeSseResponse(initialResponse);

      return {
        get cursor(): EventCursor {
          return lastCursor ?? ZERO_CURSOR;
        },
        close: closeStream,
      };
    },
  };

  return adapter;
}
