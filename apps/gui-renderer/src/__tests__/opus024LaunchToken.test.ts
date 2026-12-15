// SPDX-License-Identifier: Apache-2.0
// OPUS-024 : le renderer remet au serveur le jeton de lancement `#unleash_launch=` du mode none loopback.

import { describe, expect, it, vi } from "vitest";
import * as webBridge from "../ipc/webBridge";

const TOKEN = `${"A".repeat(21)}_${"b".repeat(21)}`; // 43 caractères base64url (256 bits)

function statusResponse(authenticated: boolean): Response {
  return new Response(
    JSON.stringify({
      auth_mode: "none",
      authenticated,
      actor_label: authenticated ? "local:none" : null,
      csrf_token: authenticated ? "csrf-0123456789abcdef0123456789abcdef" : null,
      unauthenticated_remote_warning: false,
      remote_mode: false,
      secure_context_required_for_clipboard: false,
      capabilities: { secret_write_only: false, remote_oauth: false },
    }),
    { status: 200, headers: { "Content-Type": "application/json" } },
  );
}

describe("OPUS-024 — jeton de lancement du mode none loopback", () => {
  it("présente le jeton en Authorization: Bearer sur GET /api/v1/auth/status", async () => {
    const fetchMock = vi.fn<typeof fetch>().mockResolvedValue(statusResponse(true));
    const options = { fetchImpl: fetchMock, launchToken: TOKEN };
    const adapter = webBridge.createWebTransportAdapter(options);
    await adapter.fetchAuthStatus();
    const headers = new Headers(fetchMock.mock.calls[0]?.[1]?.headers);
    expect(headers.get("Authorization")).toBe(`Bearer ${TOKEN}`);
  });

  it("lit #unleash_launch= une seule fois et l'efface de l'URL", () => {
    const replaceState = vi.fn();
    const loc = { hash: `#unleash_launch=${TOKEN}`, pathname: "/", search: "" };
    expect(webBridge.consumeLaunchTokenFromLocation(loc, { replaceState })).toBe(TOKEN);
    expect(replaceState).toHaveBeenCalledWith(null, "", "/");
  });

  it("StrictMode : deux adaptateurs successifs réutilisent le jeton lu une seule fois", async () => {
    const replaceState = vi.fn();
    vi.stubGlobal("window", {
      location: { hash: `#unleash_launch=${TOKEN}`, pathname: "/", search: "" },
      history: { replaceState },
    });
    try {
      const fetchMock = vi
        .fn<typeof fetch>()
        .mockImplementation(() => Promise.resolve(statusResponse(true)));
      await webBridge.createWebTransportAdapter({ fetchImpl: fetchMock }).fetchAuthStatus();
      await webBridge.createWebTransportAdapter({ fetchImpl: fetchMock }).fetchAuthStatus();
      const auth = fetchMock.mock.calls.map(([, init]) =>
        new Headers(init?.headers).get("Authorization"),
      );
      expect(auth).toEqual([`Bearer ${TOKEN}`, `Bearer ${TOKEN}`]);
      expect(replaceState).toHaveBeenCalledTimes(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("ignore un fragment mal formé mais l'efface quand même de l'URL", () => {
    const replaceState = vi.fn();
    const loc = { hash: "#unleash_launch=%3Cscript%3E", pathname: "/", search: "?demo=0" };
    expect(webBridge.consumeLaunchTokenFromLocation(loc, { replaceState })).toBeNull();
    expect(replaceState).toHaveBeenCalledWith(null, "", "/?demo=0");
  });
});
