// SPDX-License-Identifier: Apache-2.0
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { RemoteAuthGate } from "../../src/components/RemoteAuthGate";
import {
  consumeLaunchTokenFromLocation,
  createWebTransportAdapter,
  parseWebAuthStatus,
  parseWebLogoutResult,
  sanitizeWebBasePath,
  type WebAuthMode,
  type WebAuthStatus,
} from "../../src/ipc/webBridge";
import { createHermeticWebBackend, HERMETIC_CSRF_TOKEN } from "./hermeticWebBackend";

function unauthStatus(mode: WebAuthMode): WebAuthStatus {
  return {
    auth_mode: mode,
    authenticated: false,
    actor_label: null,
    csrf_token: null,
    unauthenticated_remote_warning: false,
    remote_mode: mode !== "none",
    secure_context_required_for_clipboard: true,
    capabilities: {
      secret_write_only: true,
      remote_oauth: false,
    },
  };
}

describe("@ci-hermetic E2E 01 — Auth modes, RBAC viewer, CSRF, launch token & logout", () => {
  it("authenticates password mode end-to-end, injects CSRF on commands, and revokes cleanly on logout", async () => {
    const user = userEvent.setup();
    const backend = createHermeticWebBackend({
      initialAuthStatus: unauthStatus("password"),
      expectedPassword: "correct-horse-battery",
      logoutResult: {
        logged_out: true,
        end_session_url: "https://sso.ci-hermetic.invalid/end-session",
        revocation_propagation: "confirmed",
      },
    });
    const onAuthRequired = vi.fn();
    const adapter = createWebTransportAdapter({
      fetchImpl: backend.fetch,
      onAuthRequired,
    });

    const initial = await adapter.fetchAuthStatus();
    expect(initial?.authenticated).toBe(false);

    const onAuthenticated = vi.fn();
    render(
      <RemoteAuthGate
        authStatus={initial ?? unauthStatus("password")}
        theme="light"
        onSubmitLogin={(payload) => adapter.login(payload)}
        onAuthenticated={onAuthenticated}
        onRetryStatus={vi.fn()}
      />,
    );

    // Reject empty credentials client-side without network call
    await user.click(screen.getByRole("button", { name: /Se connecter/i }));
    expect(screen.getByRole("alert")).toHaveTextContent(/Saisissez votre identifiant/i);

    await user.type(screen.getByLabelText(/Identifiant/i), "operator");
    await user.click(screen.getByRole("button", { name: /Se connecter/i }));
    expect(screen.getByRole("alert")).toHaveTextContent(/Saisissez votre mot de passe/i);

    // Reject wrong password via HTTP 401 without looping onAuthRequired
    await user.type(screen.getByLabelText(/^Mot de passe$/i), "wrong-pass");
    await user.click(screen.getByRole("button", { name: /Se connecter/i }));
    await waitFor(() => {
      expect(screen.getByRole("alert")).toHaveTextContent(/Identifiants refusés/i);
    });
    expect(onAuthRequired).not.toHaveBeenCalled();

    // Succeed with valid password
    const pwdInput = screen.getByLabelText(/^Mot de passe$/i);
    await user.clear(pwdInput);
    await user.type(pwdInput, "correct-horse-battery");
    await user.click(screen.getByRole("button", { name: /Se connecter/i }));
    await waitFor(() => {
      expect(onAuthenticated).toHaveBeenCalledTimes(1);
    });
    expect(adapter.getCsrfToken()).toBe(HERMETIC_CSRF_TOKEN);

    // Command sends X-Unleash-CSRF header
    await adapter.submitCommand("CreateProject", {
      project_id: null,
      aggregate_id: "00000000-0000-4000-8000-000000000201",
      expected_revision: 0,
      command_id: "00000000-0000-4000-8000-00000000c111",
      payload: { name: "CI Hermetic Project" },
    });
    const cmdCall = backend.calls.find((c) => c.pathname === "/api/v1/command/CreateProject");
    expect(cmdCall?.csrfHeader).toBe(HERMETIC_CSRF_TOKEN);

    // Logout clears CSRF and returns sanitized HTTPS end_session_url
    const logoutRes = await adapter.logout();
    expect(logoutRes.logged_out).toBe(true);
    expect(logoutRes.revocation_propagation).toBe("confirmed");
    expect(logoutRes.end_session_url).toBe("https://sso.ci-hermetic.invalid/end-session");
    expect(adapter.getCsrfToken()).toBeNull();
  });

  it("handles one_time_code, oidc, trusted_proxy, persistent_confined_ui and none modes", async () => {
    const user = userEvent.setup();
    const backend = createHermeticWebBackend({
      initialAuthStatus: unauthStatus("one_time_code"),
      expectedOtp: "987654",
    });
    const adapter = createWebTransportAdapter({ fetchImpl: backend.fetch });
    const onAuthenticated = vi.fn();

    const { rerender } = render(
      <RemoteAuthGate
        authStatus={unauthStatus("one_time_code")}
        theme="dark"
        onSubmitLogin={(payload) => adapter.login(payload)}
        onAuthenticated={onAuthenticated}
        onRetryStatus={vi.fn()}
        postLogoutPropagation="pending_propagation"
        postLogoutEndSessionUrl="https://sso.ci-hermetic.invalid/out"
      />,
    );
    expect(screen.getByText(/propagation vers les autres réplicas/i)).toBeInTheDocument();
    // Empty OTP rejected client-side
    await user.click(screen.getByRole("button", { name: /Valider le code/i }));
    expect(screen.getByText(/Saisissez ou collez le code à usage unique/i)).toBeInTheDocument();
    // Invalid OTP rejected by backend 401
    await user.type(screen.getByLabelText(/Code à usage unique/i), "000000");
    await user.click(screen.getByRole("button", { name: /Valider le code/i }));
    await waitFor(() => {
      expect(screen.getByText(/Code unique invalide/i)).toBeInTheDocument();
    });
    // Valid OTP succeeds
    const otpInput = screen.getByLabelText(/Code à usage unique/i);
    await user.clear(otpInput);
    await user.type(otpInput, "987654");
    await user.click(screen.getByRole("button", { name: /Valider le code/i }));
    await waitFor(() => {
      expect(onAuthenticated).toHaveBeenCalledTimes(1);
    });

    // OIDC navigation callback
    const navSpy = vi.fn();
    rerender(
      <RemoteAuthGate
        authStatus={unauthStatus("oidc")}
        theme="light"
        onSubmitLogin={(payload) => adapter.login(payload)}
        onAuthenticated={onAuthenticated}
        onRetryStatus={vi.fn()}
        onNavigateUrl={navSpy}
        postLogoutPropagation="failed"
        postLogoutEndSessionUrl="javascript:alert(1)"
      />,
    );
    expect(screen.queryByTestId("oidc-end-session-link")).not.toBeInTheDocument();
    await user.click(screen.getByTestId("remote-auth-oidc-button"));
    expect(navSpy).toHaveBeenCalledWith("/api/v1/auth/oidc/login");

    // trusted_proxy, persistent_confined_ui and none launch-link headings
    for (const mode of ["trusted_proxy", "persistent_confined_ui", "none"] as const) {
      rerender(
        <RemoteAuthGate
          authStatus={unauthStatus(mode)}
          theme="light"
          onSubmitLogin={(payload) => adapter.login(payload)}
          onAuthenticated={onAuthenticated}
          onRetryStatus={vi.fn()}
          postLogoutPropagation={mode === "none" ? "local_only" : "unconfirmed"}
        />,
      );
      expect(screen.getByRole("heading")).toBeInTheDocument();
    }
  });

  it("enforces read_only RBAC block, strips #unleash_launch token, and sanitizes base paths & logout URLs", async () => {
    const validToken = "A".repeat(43);
    const replaceState = vi.fn();
    const extracted = consumeLaunchTokenFromLocation(
      { hash: `#unleash_launch=${validToken}&tab=overview`, pathname: "/app", search: "?v=1" },
      { replaceState },
    );
    expect(extracted).toBe(validToken);
    expect(replaceState).toHaveBeenCalledWith(null, "", "/app?v=1#tab=overview");

    // Invalid short token is stripped and rejected
    const badExtracted = consumeLaunchTokenFromLocation(
      { hash: "#unleash_launch=short", pathname: "/", search: "" },
      { replaceState },
    );
    expect(badExtracted).toBeNull();

    // Base path sanitization rejects traversal and double slashes
    expect(sanitizeWebBasePath("/ui-proxy/workspaces/ws-1/")).toBe("/ui-proxy/workspaces/ws-1");
    expect(sanitizeWebBasePath("/ui-proxy/../admin")).toBe("");
    expect(sanitizeWebBasePath("//evil.example")).toBe("");

    // Viewer read_only session blocks submitCommand before hitting the network
    const backend = createHermeticWebBackend({
      initialAuthStatus: {
        auth_mode: "oidc",
        authenticated: true,
        actor_label: "oidc:viewer",
        read_only: true,
        csrf_token: HERMETIC_CSRF_TOKEN,
        unauthenticated_remote_warning: false,
        remote_mode: true,
        secure_context_required_for_clipboard: true,
        capabilities: { secret_write_only: true, remote_oauth: false },
      },
    });
    const adapter = createWebTransportAdapter({
      fetchImpl: backend.fetch,
      launchToken: validToken,
    });
    const st = await adapter.fetchAuthStatus();
    expect(st?.read_only).toBe(true);
    expect(backend.calls[0]?.authHeader).toBe(`Bearer ${validToken}`);

    await expect(
      adapter.submitCommand("CreateProject", {
        project_id: null,
        aggregate_id: "00000000-0000-4000-8000-000000000201",
        expected_revision: 0,
        command_id: "00000000-0000-4000-8000-00000000c222",
        payload: {},
      }),
    ).rejects.toThrow(/lecture seule/i);
    expect(backend.calls.some((c) => c.pathname.startsWith("/api/v1/command/"))).toBe(false);

    // Reject hostile non-HTTPS logout redirect URLs
    const parsedLogout = parseWebLogoutResult({
      logged_out: true,
      end_session_url: "http://insecure.example/logout",
      revocation_propagation: "bogus",
    });
    expect(parsedLogout.end_session_url).toBeNull();
    expect(parsedLogout.revocation_propagation).toBe("unconfirmed");

    // Reject malformed auth status payloads
    expect(parseWebAuthStatus(null)).toBeNull();
    expect(parseWebAuthStatus({ auth_mode: "unknown", authenticated: true })).toBeNull();
  });
});
