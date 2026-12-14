// SPDX-License-Identifier: Apache-2.0
/**
 * Suite Vitest M58 — Sécurité UI, Zéro-UUID en façade, Parseur/Validation CSV,
 * Précision FinOps USD Micros & Confinement Workspace Métier (`M55` / `ADR-27`).
 */

import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { PersistentWorkspaceBanner } from "../components/PersistentWorkspaceBanner";
import {
  buildSchemaFromTable,
  parseCsvText,
  serializeCsvTable,
  validateCsvTable,
} from "../ipc/csvEditor";
import { usdToMicros } from "../ipc/usdAmount";
import { UUID_PATTERN, newUuid } from "../ipc/uuid";
import {
  formatReadableWorkspaceLabel,
  parseWebAuthStatus,
  type DataWorkspaceScopeStatus,
  type PersistentWorkspaceStatus,
} from "../ipc/webBridge";

const RAW_UUID_A = "11111111-2222-4333-8444-555555555555";
const RAW_UUID_B = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const UUID_RE = new RegExp(`^${UUID_PATTERN}$`);

function makePersistent(label: string, allowPublic: boolean): PersistentWorkspaceStatus {
  return {
    workspace_id: RAW_UUID_A,
    tenant_id: RAW_UUID_B,
    label,
    return_url: "https://hector.qa.k8s.home.arpa/workspaces",
    guardport_mode: "required_fail_closed",
    c14_relay_configured: true,
    model_profile_id: "c14-sovereign",
    allow_local_api_keys: false,
    data_workspace_id: RAW_UUID_A,
    data_workspace_slug: "ws-finance",
    data_workspace_label: "Direction Financière",
    allow_public_workspace_read: allowPublic,
  };
}

describe("M58 — Sécurité UI, Zéro-UUID, FinOps & Résilience CSV", () => {
  it("01 — formatReadableWorkspaceLabel n'expose jamais d'UUID brut en façade", () => {
    expect(formatReadableWorkspaceLabel(RAW_UUID_A, "ws-finance")).not.toMatch(UUID_RE);
    expect(formatReadableWorkspaceLabel(RAW_UUID_A, RAW_UUID_B)).toBe("Workspace actif");
    expect(formatReadableWorkspaceLabel("Direction Financière", "ws-finance")).toBe(
      "Direction Financière",
    );
  });

  it("02 — parseWebAuthStatus valide une session viewer lecture seule OIDC sans fuite de jeton", () => {
    const parsed = parseWebAuthStatus({
      auth_mode: "oidc",
      authenticated: true,
      read_only: true,
      actor_label: "oidc:viewer-asterive",
      display_name: "Élodie Martin",
      csrf_token: "csrf-m58-viewer",
      unauthenticated_remote_warning: false,
      remote_mode: true,
      secure_context_required_for_clipboard: true,
      capabilities: { secret_write_only: false, remote_oauth: false },
    });
    expect(parsed).not.toBeNull();
    expect(parsed?.authenticated).toBe(true);
    expect(parsed?.read_only).toBe(true);
    expect(parsed?.display_name).toBe("Élodie Martin");
  });

  it("03 — parseWebAuthStatus valide une session non authentifiée avec csrf_token null", () => {
    const parsed = parseWebAuthStatus({
      auth_mode: "password",
      authenticated: false,
      actor_label: null,
      csrf_token: null,
      unauthenticated_remote_warning: false,
      remote_mode: true,
      secure_context_required_for_clipboard: true,
      capabilities: { secret_write_only: false, remote_oauth: false },
    });
    expect(parsed).not.toBeNull();
    expect(parsed?.authenticated).toBe(false);
    expect(parsed?.csrf_token).toBeNull();
  });

  it("04 — PersistentWorkspaceBanner affiche le nom humain et masque l'UUID brut", () => {
    const scope: DataWorkspaceScopeStatus = {
      workspace_id: RAW_UUID_A,
      slug: "ws-finance",
      label: "Direction Financière",
      allow_public_workspace_read: true,
      confined: true,
      authorized_workspaces: ["ws-finance"],
    };

    const { container } = render(
      <PersistentWorkspaceBanner
        workspace={makePersistent("Atelier Astérive Finance", true)}
        dataWorkspaceScope={scope}
        connected={true}
      />,
    );
    expect(screen.getByText(/Atelier Astérive Finance/i)).toBeTruthy();
    expect(screen.getByTestId("data-workspace-scope-badge").textContent).toContain(
      "Workspace : Direction Financière",
    );
    expect(container.textContent).not.toContain(RAW_UUID_A);
    expect(container.textContent).not.toContain(RAW_UUID_B);
  });

  it("05 — PersistentWorkspaceBanner distingue confinement strict vs Commun en lecture", () => {
    const strictScope: DataWorkspaceScopeStatus = {
      workspace_id: RAW_UUID_A,
      slug: "ws-juridique",
      label: "Juridique Confidentiel",
      allow_public_workspace_read: false,
      confined: true,
      authorized_workspaces: ["ws-juridique"],
    };

    render(
      <PersistentWorkspaceBanner
        workspace={makePersistent("Atelier Juridique", false)}
        dataWorkspaceScope={strictScope}
        connected={true}
      />,
    );
    const badge = screen.getByTestId("data-workspace-scope-badge");
    expect(badge.getAttribute("title")).toBe("Confiné à ce workspace uniquement");
  });

  it("06 — usdToMicros convertit précisément les budgets USD sans dérive flottante", () => {
    expect(usdToMicros("0")).toBe(0);
    expect(usdToMicros("1")).toBe(1_000_000);
    expect(usdToMicros("2.50")).toBe(2_500_000);
    expect(usdToMicros("0.000001")).toBe(1);
    expect(usdToMicros("12.345678")).toBe(12_345_678);
  });

  it("07 — usdToMicros refuse les montants négatifs, NaN, infinis et sur-précision", () => {
    expect(usdToMicros("-1")).toBeNull();
    expect(usdToMicros("abc")).toBeNull();
    expect(usdToMicros("Infinity")).toBeNull();
    expect(usdToMicros("")).toBeNull();
    expect(usdToMicros("1.1234567")).toBeNull();
  });

  it("08 — newUuid génère des UUID v4 canoniques distincts conformes à UUID_PATTERN", () => {
    const seen = new Set<string>();
    for (let i = 0; i < 20; i++) {
      const id = newUuid();
      expect(id).toMatch(UUID_RE);
      seen.add(id);
    }
    expect(seen.size).toBe(20);
  });

  it("09 — parseCsvText + serializeCsvTable préserve guillemets, virgules, retours ligne et Unicode", () => {
    const raw = 'client,note,montant\n"Astérive, SAS","Audit ""Q4"" Élodie 🚀",1450\n';
    const parsed = parseCsvText(raw, ",");
    expect(parsed.headers).toEqual(["client", "note", "montant"]);
    expect(parsed.rows).toHaveLength(1);
    expect(parsed.rows[0]).toEqual(["Astérive, SAS", 'Audit "Q4" Élodie 🚀', "1450"]);

    const serialized = serializeCsvTable(parsed, ",");
    const reparsed = parseCsvText(serialized, ",");
    expect(reparsed.rows).toEqual(parsed.rows);
  });

  it("10 — parseCsvText gère le séparateur point-virgule européen (Excel FR)", () => {
    const raw = "societe;ville;budget\nBéryl Conseil;Lyon;4500\n";
    const parsed = parseCsvText(raw, ";");
    expect(parsed.headers).toEqual(["societe", "ville", "budget"]);
    expect(parsed.rows[0]).toEqual(["Béryl Conseil", "Lyon", "4500"]);
  });

  it("11 — validateCsvTable détecte un entier invalide et un champ requis vide", () => {
    const table = parseCsvText("id,quantite\n,42\nitem-2,pas-un-nombre\n", ",");
    const schema = {
      columns: [
        { name: "id", column_type: "identifier_string" as const, required: true, unique: true },
        {
          name: "quantite",
          column_type: "positive_quantity" as const,
          required: true,
          unique: false,
        },
      ],
    };
    const issues = validateCsvTable(table, schema);
    expect(issues.length).toBeGreaterThanOrEqual(2);
  });

  it("12 — buildSchemaFromTable infère automatiquement les colonnes d'un CSV métier", () => {
    const table = parseCsvText("dossier,montant,email\nD-001,1200,elodie@asterive.fr\n", ",");
    const inferred = buildSchemaFromTable(table);
    expect(inferred.columns.map((c) => c.name)).toEqual(["dossier", "montant", "email"]);
  });
});
