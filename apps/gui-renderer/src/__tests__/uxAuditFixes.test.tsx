// SPDX-License-Identifier: Apache-2.0

import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { App } from "../App";
import { TerminalPanel } from "../components/TerminalPanel";
import { createTauriTransportAdapter } from "../ipc/tauriBridge";
import type { CommandReceipt, EventCursor, QueryResponse } from "../ipc/types";
import { ConnectorsSpace } from "../spaces/ConnectorsSpace";
import { OverviewSpace } from "../spaces/OverviewSpace";
import { SettingsSpace } from "../spaces/SettingsSpace";
import { TerminalsSpace } from "../spaces/TerminalsSpace";
import { FixtureTransport } from "../test/fixtureTransport";
import appCssRaw from "virtual:app-css";
import tokensCssRaw from "virtual:tokens-css";

const PROJECT_A_ID = "00000000-0000-4000-8000-000000000101";
const PROJECT_B_ID = "00000000-0000-4000-8000-000000000102";
const MISSION_ID = "00000000-0000-4000-8000-000000000201";
const GOAL_ID = "00000000-0000-4000-8000-000000000251";
const STREAM_ID = "00000000-0000-4000-8000-000000000301";
const TERMINAL_ID = "00000000-0000-4000-8000-000000000401";
const PROCESS_RUN_UUID = "00000000-0000-4000-8000-000000000402";
const LEASE_ID = "00000000-0000-4000-8000-000000000403";
const BACKUP_ID = "00000000-0000-4000-8000-000000000501";
const ACTION_APPROVAL_ID = "00000000-0000-4000-8000-000000000601";
const AUTHORITY_GENERATION = "00000000-0000-4000-8000-000000000701";
const VALIDATION_ID_1 = "00000000-0000-4000-8000-000000000801";
const DIGEST_1 = `sha256:${"33".repeat(32)}`;
const CONTENT_HASH_1 = `sha256:${"44".repeat(32)}`;
const CONTENT_HASH_2 = `sha256:${"55".repeat(32)}`;
const VALIDATION_RECEIPT_ID = "00000000-0000-4000-8000-000000000987";
const NOTION_ACCOUNT_TARGET_ID = "00000000-0000-4000-8000-000000000902";
const WATERMARK: EventCursor = { stream_id: STREAM_ID, sequence: 10 };

function okQuery(result: unknown, sequence = 10): QueryResponse {
  return {
    request_id: "00000000-0000-4000-8000-000000000001",
    watermark: { stream_id: STREAM_ID, sequence },
    result,
  };
}

function okReceipt(
  command_id: string,
  aggregate_id: string,
  new_revision: number,
  result_ref: string | null = null,
): CommandReceipt {
  return {
    receipt_id: "00000000-0000-4000-8000-000000000999",
    command_id,
    aggregate_id,
    accepted_at: "2026-12-02T12:00:00Z",
    new_revision,
    operation_id: null,
    state: "completed",
    event_cursor: WATERMARK,
    result_ref,
  };
}

function hexToLinearChannel(component: number): number {
  const c = component / 255;
  return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
}

function relativeLuminance(hex: string): number {
  const normalized = hex.replace("#", "").trim();
  const r = Number.parseInt(normalized.slice(0, 2), 16);
  const g = Number.parseInt(normalized.slice(2, 4), 16);
  const b = Number.parseInt(normalized.slice(4, 6), 16);
  return (
    0.2126 * hexToLinearChannel(r) + 0.7152 * hexToLinearChannel(g) + 0.0722 * hexToLinearChannel(b)
  );
}

function contrastRatio(hexA: string, hexB: string): number {
  const lumA = relativeLuminance(hexA);
  const lumB = relativeLuminance(hexB);
  const lighter = Math.max(lumA, lumB);
  const darker = Math.min(lumA, lumB);
  return (lighter + 0.05) / (darker + 0.05);
}

function extractCssVar(
  block: string,
  varName: string,
  lookup: ReadonlyMap<string, string>,
): string {
  const escaped = varName.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = new RegExp(`${escaped}\\s*:\\s*([^;]+);`, "i").exec(block);
  if (!match?.[1]) {
    throw new Error(`CSS token ${varName} absent`);
  }
  const rawVal = match[1].trim();
  const varRef = /^var\((--[a-z0-9-]+)\)$/i.exec(rawVal);
  if (varRef?.[1]) {
    const resolved = lookup.get(varRef[1]);
    if (!resolved) {
      throw new Error(`CSS reference ${varRef[1]} non résolue`);
    }
    return resolved;
  }
  return rawVal;
}

function collectCssVars(block: string): Map<string, string> {
  const map = new Map<string, string>();
  const pattern = /(--[a-z0-9-]+)\s*:\s*([^;]+);/gi;
  let m: RegExpExecArray | null = pattern.exec(block);
  while (m !== null) {
    if (m[1] && m[2]) {
      map.set(m[1], m[2].trim());
    }
    m = pattern.exec(block);
  }
  for (const [key, val] of map.entries()) {
    const varRef = /^var\((--[a-z0-9-]+)\)$/i.exec(val);
    if (varRef?.[1]) {
      const target = map.get(varRef[1]);
      if (target) {
        map.set(key, target);
      }
    }
  }
  return map;
}

afterEach(() => {
  window.history.replaceState({}, "", "/");
  document.documentElement.removeAttribute("data-theme");
  window.innerWidth = 1024;
});

describe("Correctifs Audit UX GUI (V1-00..V1-09, S-01..S-03)", () => {
  it("V1-00 : hors pont Tauri (non-démo), échoue avec Service indisponible sans reçu synthétique et conserve la saisie", async () => {
    const adapter = createTauriTransportAdapter();
    await expect(
      adapter.executeQuery("GetOverview", { project_id: null, payload: {} }),
    ).rejects.toThrow(/Service indisponible/i);
    await expect(
      adapter.submitCommand("CreateProject", {
        project_id: PROJECT_A_ID,
        aggregate_id: PROJECT_A_ID,
        expected_revision: 0,
        command_id: "00000000-0000-4000-8000-000000000055",
        payload: { name: "Atlas" },
      }),
    ).rejects.toThrow(/Service indisponible/i);
    await expect(
      adapter.subscribeEvents({ project_id: null, aggregate_id: null, batch_limit: 50 }, () => {}),
    ).rejects.toThrow(/Service indisponible/i);

    const user = userEvent.setup();
    render(<App />);
    const projectInput = screen.getByLabelText(/Nom du projet/i);
    await user.type(projectInput, "Mon Projet");
    await user.click(screen.getByRole("button", { name: /Créer le projet/i }));

    const feedback = await screen.findByTestId("overview-command-feedback");
    expect(feedback).toHaveTextContent(/Service indisponible/i);
    expect(feedback).not.toHaveTextContent(/rcpt-/i);
    expect(feedback).not.toHaveTextContent(/CreateProject · accepted/i);
    expect(projectInput).toHaveValue("Mon Projet");

    // Le mode ?demo=1 reste explicitement isolé
    window.history.replaceState({}, "", "/?demo=1");
    const demoAdapter = createTauriTransportAdapter();
    const demoReceipt = await demoAdapter.submitCommand("CreateProject", {
      project_id: PROJECT_A_ID,
      aggregate_id: PROJECT_A_ID,
      expected_revision: 0,
      command_id: "00000000-0000-4000-8000-000000000056",
      payload: { name: "Demo" },
    });
    expect(demoReceipt.receipt_id).toContain("demo");
    expect(demoReceipt.result_ref).toContain("demo");
  });

  it("V1-01 : jamais de zéros factices en erreur, garde données périmées, distingue diff vide vs erreur, Coût inconnu et titre mission humain", async () => {
    const user = userEvent.setup();
    let overviewMode: "error" | "ok" = "error";
    let projectsMode: "error" | "ok" = "error";
    let mutationCalls = 0;

    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: () =>
          Promise.resolve(okQuery({ mode: "ready", authority_generation: AUTHORITY_GENERATION })),
        GetOverview: () => {
          if (overviewMode === "error") {
            return Promise.reject(
              Object.assign(new Error("GetOverview refusé"), { code: "InternalError" }),
            );
          }
          return Promise.resolve(
            okQuery({
              mode: "ready",
              projects_count: 1,
              active_goals_count: 2,
              active_missions_count: 1,
              active_runs_count: 1,
              active_slots: 1,
              configured_limit: 5,
              hard_max_limit: 50,
              tasks: [],
              alerts: [],
              guided_setup_drafts: [],
            }),
          );
        },
        ListProjects: () => {
          if (projectsMode === "error") {
            return Promise.reject(
              Object.assign(new Error("ListProjects refusé"), { code: "InternalError" }),
            );
          }
          return Promise.resolve(
            okQuery([
              {
                project_id: PROJECT_A_ID,
                name: "Alpha",
                description: "Projet Alpha",
                weight: 1,
                revision: 2,
                repositories: [{ repo_id: "repo-alpha", root_path: "/repos/alpha" }],
              },
            ]),
          );
        },
        ListMissions: () =>
          Promise.resolve(
            okQuery([
              {
                mission_id: MISSION_ID,
                project_id: PROJECT_A_ID,
                goal_id: GOAL_ID,
                title: MISSION_ID,
                owner_kind: "human",
                owner_ref: "louis",
                completion_policy: "human",
                state: "active",
                revision: 1,
              },
            ]),
          ),
        ListGoals: () =>
          Promise.resolve(
            okQuery([
              {
                goal_id: GOAL_ID,
                project_id: PROJECT_A_ID,
                title: "Livrer la V1 qualifiée",
                completion_policy: "human",
                definition_ref: "goal:v1",
                state: "active",
                revision: 1,
              },
            ]),
          ),
        GetWorkspaceDiff: () =>
          Promise.resolve(
            okQuery({
              base_ref: "HEAD",
              target_ref: "worktree",
              entries: [],
              lines: [],
              truncated: false,
            }),
          ),
        ListAgents: okQuery([]),
        ListReports: okQuery([]),
        ListProcesses: okQuery([]),
        ListAlerts: okQuery([]),
        GetActivitySnapshot: okQuery({
          stream_id: STREAM_ID,
          sequence: 10,
          active_runs: 1,
          active_terminals: 0,
          unknown_outcome_actions: 0,
          recent_events: [],
        }),
        SearchEvents: okQuery({ items: [], next_cursor: null }),
      },
      commands: {
        CreateProject: () => {
          mutationCalls += 1;
          return okReceipt("cmd", PROJECT_A_ID, 1);
        },
      },
    });

    render(<App transport={transport} />);
    await within(screen.getByRole("banner")).findByText("Connexion locale · connecté");
    await user.click(screen.getByRole("tab", { name: "Vue d'ensemble" }));
    await user.click(screen.getByText("État du système et activité détaillée"));
    const homeSummary = () => screen.getByTestId("connected-home-summary");
    await waitFor(() => {
      expect(homeSummary()).toHaveTextContent(/Compteurs indisponibles/i);
    });
    expect(homeSummary()).toHaveTextContent(/Coût inconnu/i);
    expect(homeSummary()).not.toHaveTextContent(/aucune dépense enregistrée/i);
    expect(homeSummary()).not.toHaveTextContent(/\$0\.00/);
    expect(homeSummary()).not.toHaveTextContent(/Aucun projet ni mission active/i);
    expect(homeSummary()).not.toHaveTextContent(/Projets : 0/);

    // Le titre principal de mission ne doit pas être l'UUID brut
    // HomeDiagnosticsContents est monté en lazy() : ListMissions/ListGoals se résolvent après le 1er rendu.
    const missionHeading = await screen.findByRole("heading", {
      level: 2,
      name: /Livrer la V1 qualifiée|Mission active/i,
    });
    expect(missionHeading.textContent).not.toContain(MISSION_ID);

    // Le diff valide vide s'affiche « Alpha · HEAD → WORKTREE · aucun changement »
    overviewMode = "ok";
    projectsMode = "ok";
    await user.click(within(homeSummary()).getByRole("button", { name: /Réessayer/i }));
    expect(mutationCalls).toBe(0);

    expect(
      await screen.findByText(/Alpha · HEAD → WORKTREE · aucun changement/i),
    ).toBeInTheDocument();
    await waitFor(() => {
      expect(homeSummary()).toHaveTextContent(/Projets : 1 · Goals : 2/i);
    });

    // Coupure ultérieure de GetOverview : conserve les compteurs précédents comme périmés sans remplacer par 0
    overviewMode = "error";
    await user.click(screen.getByRole("button", { name: /Actualiser la vue/i }));
    await waitFor(() => {
      expect(homeSummary()).toHaveTextContent(/Compteurs indisponibles/i);
    });
    expect(homeSummary()).toHaveTextContent(/Projets : 1 · Goals : 2/i);
    expect(homeSummary()).toHaveTextContent(/\(périmé\)/i);
    expect(homeSummary()).not.toHaveTextContent(/Projets : 0/);

    // Rétablissement GetOverview puis coupure post-succès de ListProjects : affiche (périmé) + Compteurs indisponibles
    overviewMode = "ok";
    projectsMode = "error";
    await user.click(screen.getByRole("button", { name: /Actualiser la vue/i }));
    await waitFor(() => {
      expect(homeSummary()).toHaveTextContent(/Compteurs indisponibles/i);
    });
    expect(homeSummary()).toHaveTextContent(/\(périmé\)/i);
  });

  it("V1-02 : unifie un seul contrôle Envoyer au terminal avec contrat exact, conservation texte et focus au refus", async () => {
    const user = userEvent.setup();
    let failSend = true;
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_A_ID, name: "Alpha", revision: 1 }]),
        ListProcesses: okQuery([
          {
            terminal_id: TERMINAL_ID,
            process_run_uuid: PROCESS_RUN_UUID,
            worktree: ".claude/worktrees/alpha",
            lease_id: LEASE_ID,
            fence: 4,
            control_revision: 2,
            next_input_seq: 3,
            state: "running",
          },
        ]),
        ReadTerminalLog: okQuery({
          terminal_id: TERMINAL_ID,
          process_run_uuid: PROCESS_RUN_UUID,
          text: "[pty] prêt",
          durable_log_seq: 1,
          log: { durable_watermark_seq: 1, segments: [] },
        }),
        InspectRecovery: okQuery({ items: [] }),
      },
      commands: {
        SendTerminalInput: ({ command_id, aggregate_id }) => {
          if (failSend) {
            return Promise.reject(
              Object.assign(new Error("Lease expiré"), {
                code: "ContractViolation",
                retry_class: "never",
              }),
            );
          }
          return okReceipt(command_id, aggregate_id, 3);
        },
      },
    });

    const { unmount } = render(<TerminalsSpace transport={transport} />);
    await screen.findAllByText(/\[pty\] prêt/);

    // Un seul champ Envoyer au terminal dans Activity (aucun doublon TerminalPanel divergent)
    const inputs = screen.getAllByTestId("terminals-pty-input");
    expect(inputs).toHaveLength(1);
    const input = inputs[0] as HTMLInputElement;
    const sendButtons = screen.getAllByRole("button", { name: /Envoyer au terminal/i });
    expect(sendButtons).toHaveLength(1);

    await user.type(input, "echo ok");
    await user.click(sendButtons[0] as HTMLButtonElement);

    await waitFor(() => {
      expect(screen.getByTestId("terminals-command-feedback")).toHaveTextContent(/Lease expiré/i);
    });
    expect(input).toHaveValue("echo ok");
    expect(document.activeElement).toBe(input);

    // Vérifie que TerminalPanel standalone utilise le même contrat exact (UUID, payload_bytes, input_seq)
    unmount();
    failSend = false;
    render(
      <TerminalPanel
        transport={transport}
        terminal={{
          processRunUuid: PROCESS_RUN_UUID,
          terminalId: TERMINAL_ID,
          projectId: PROJECT_A_ID,
          worktree: ".claude/worktrees/alpha",
          leaseId: LEASE_ID,
          fence: 4,
          controlRevision: 2,
          nextInputSeq: 3,
          attached: true,
          initialLines: ["[pty] prêt"],
        }}
      />,
    );
    const panelInput = screen.getByTestId("terminals-pty-input");
    await user.type(panelInput, "pwd");
    await user.click(screen.getByRole("button", { name: /Envoyer au terminal/i }));
    await waitFor(() => {
      expect(transport.commands("SendTerminalInput")).toHaveLength(2);
    });
    const standaloneCmd = transport.commands("SendTerminalInput")[1]?.request;
    expect(standaloneCmd?.command_id).not.toMatch(/^cmd-pty-/);
    expect(standaloneCmd?.aggregate_id).toBe(TERMINAL_ID);
    expect(standaloneCmd?.expected_revision).toBe(2);
    expect(standaloneCmd?.payload).toMatchObject({
      terminal_id: TERMINAL_ID,
      process_run_uuid: PROCESS_RUN_UUID,
      lease_id: LEASE_ID,
      fence: 4,
      input_seq: 3,
      payload_bytes: Array.from(new TextEncoder().encode("pwd\n")),
    });
  });

  it("V1-03 : découvre une sauvegarde connue après réouverture, valide à révision 0 et confirme explicitement la restauration", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([]),
        ListProcesses: okQuery([]),
        InspectRecovery: okQuery({ items: [] }),
        SearchEvents: okQuery({
          items: [
            {
              event_id: "00000000-0000-4000-8000-000000000511",
              stream_id: STREAM_ID,
              sequence: 42,
              event_type: "BackupRequested",
              schema_version: 1,
              occurred_at: "2026-12-02T11:00:00Z",
              recorded_at: "2026-12-02T11:00:00Z",
              project_id: null,
              aggregate_id: BACKUP_ID,
              aggregate_revision: 1,
              actor_ref: "louis",
              correlation_id: STREAM_ID,
              causation: { kind: "command", id: BACKUP_ID },
              command_id: null,
              payload_hash: DIGEST_1,
              payload: { backup_id: BACKUP_ID },
              sensitivity: "public",
            },
          ],
          next_cursor: null,
        }),
        GetBackupManifest: okQuery({
          backup_id: BACKUP_ID,
          authority_generation: AUTHORITY_GENERATION,
          lineage_status: "current",
          state: "validated",
          action_state: "completed",
          blocked_reason: null,
          manifest: { schema_version: 23 },
          manifest_digest: DIGEST_1,
        }),
      },
      commands: {
        ValidateBackup: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, 1, `backup-validated:${aggregate_id}`),
        RestoreBackup: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, 1, `restore-requested:${aggregate_id}`),
      },
    });

    render(<TerminalsSpace transport={transport} />);
    await user.click(screen.getByText("Sauvegardes et restauration", { selector: "summary" }));
    const backupSection = await screen.findByRole("region", {
      name: /Sauvegardes et restauration/i,
    });
    const summary = within(backupSection).getByTestId("selected-backup-summary");
    await waitFor(() => {
      expect(summary).toHaveTextContent(/Sauvegarde sélectionnée/i);
      expect(summary).toHaveTextContent(/Validée/i);
    });
    await user.click(
      within(summary).getByText("Détails techniques de la sauvegarde", { selector: "summary" }),
    );
    expect(within(summary).getByText(`Identifiant ${BACKUP_ID}`)).toBeVisible();

    await user.click(within(backupSection).getByRole("button", { name: "Valider la sauvegarde" }));
    await waitFor(() => {
      expect(transport.commands("ValidateBackup")).toHaveLength(1);
    });
    expect(transport.commands("ValidateBackup")[0]?.request).toMatchObject({
      project_id: null,
      aggregate_id: BACKUP_ID,
      expected_revision: 0,
      payload: { backup_id: BACKUP_ID },
    });

    // Confirmation explicite nommant l'ID et l'impact avant d'exécuter RestoreBackup
    const restoreButton = within(backupSection).getByRole("button", {
      name: "Restaurer la sauvegarde",
    });
    await user.click(restoreButton);
    const confirmBox = await screen.findByTestId("restore-backup-confirmation");
    expect(confirmBox).toHaveTextContent(BACKUP_ID);
    expect(confirmBox).toHaveTextContent(/lignée restaurée/i);

    await user.click(within(confirmBox).getByRole("button", { name: /Annuler/i }));
    expect(transport.commands("RestoreBackup")).toHaveLength(0);

    await user.click(restoreButton);
    const confirmBox2 = await screen.findByTestId("restore-backup-confirmation");
    await user.click(
      within(confirmBox2).getByRole("button", { name: /Confirmer la restauration/i }),
    );
    await waitFor(() => {
      expect(transport.commands("RestoreBackup")).toHaveLength(1);
    });
    expect(transport.commands("RestoreBackup")[0]?.request).toMatchObject({
      project_id: null,
      aggregate_id: BACKUP_ID,
      expected_revision: 0,
      payload: {
        backup_id: BACKUP_ID,
        confirm_exclusive_recovery: true,
        expected_manifest_digest: DIGEST_1,
      },
    });
  });

  it("V1-04 & V1-08 : déclare les tokens OVPT, bordures de contrôle >= 3:1 clair/sombre, typographie 16px et portail palette sombre", async () => {
    const lightBlock = /:root,\s*\[data-theme="light"\]\s*\{([\s\S]*?)\}/m.exec(tokensCssRaw)?.[1];
    const darkBlock = /\[data-theme="dark"\]\s*\{([\s\S]*?)\}/m.exec(tokensCssRaw)?.[1];
    expect(lightBlock).toBeTruthy();
    expect(darkBlock).toBeTruthy();

    const lightVars = collectCssVars(lightBlock ?? "");
    const darkVars = collectCssVars(darkBlock ?? "");

    expect(extractCssVar(lightBlock ?? "", "--ovpt-bg", lightVars).toLowerCase()).toBe("#f8f8f6");
    expect(extractCssVar(lightBlock ?? "", "--ovpt-text", lightVars).toLowerCase()).toBe("#111210");
    expect(extractCssVar(lightBlock ?? "", "--ovpt-ink", lightVars).toLowerCase()).toBe("#111210");
    expect(extractCssVar(lightBlock ?? "", "--ovpt-nav", lightVars).toLowerCase()).toBe("#111210");
    expect(extractCssVar(lightBlock ?? "", "--ovpt-accent", lightVars).toLowerCase()).toBe(
      "#e2f471",
    );
    expect(extractCssVar(lightBlock ?? "", "--ovpt-accent-hover", lightVars).toLowerCase()).toBe(
      "#eaf98b",
    );
    expect(extractCssVar(lightBlock ?? "", "--ovpt-accent-text", lightVars).toLowerCase()).toBe(
      "#141805",
    );
    expect(extractCssVar(lightBlock ?? "", "--ovpt-panel", lightVars).toLowerCase()).toBe(
      "#f1f1ed",
    );
    expect(extractCssVar(lightBlock ?? "", "--ovpt-border", lightVars).toLowerCase()).toBe(
      "#e4e4de",
    );
    expect(extractCssVar(lightBlock ?? "", "--ovpt-muted", lightVars).toLowerCase()).toBe(
      "#575852",
    );
    expect(extractCssVar(lightBlock ?? "", "--ovpt-title-muted", lightVars).toLowerCase()).toBe(
      "#676961",
    );
    expect(extractCssVar(lightBlock ?? "", "--ovpt-focus", lightVars).toLowerCase()).toBe(
      "#4f46e5",
    );

    expect(contrastRatio("#e2f471", "#141805")).toBeGreaterThanOrEqual(14);
    expect(contrastRatio("#676961", "#f8f8f6")).toBeGreaterThanOrEqual(4.5);
    const lightCtrlBorder = extractCssVar(lightBlock ?? "", "--color-control-border", lightVars);
    const lightBg = extractCssVar(lightBlock ?? "", "--color-background", lightVars);
    const lightSubtle = extractCssVar(lightBlock ?? "", "--color-surface-subtle", lightVars);
    expect(contrastRatio(lightCtrlBorder, lightBg)).toBeGreaterThanOrEqual(3);
    expect(contrastRatio(lightCtrlBorder, lightSubtle)).toBeGreaterThanOrEqual(3);

    const darkCtrlBorder = extractCssVar(darkBlock ?? "", "--color-control-border", darkVars);
    const darkSurface = extractCssVar(darkBlock ?? "", "--color-surface", darkVars);
    const darkSubtle = extractCssVar(darkBlock ?? "", "--color-surface-subtle", darkVars);
    expect(contrastRatio(darkCtrlBorder, darkSurface)).toBeGreaterThanOrEqual(3);
    expect(contrastRatio(darkCtrlBorder, darkSubtle)).toBeGreaterThanOrEqual(3);

    expect(lightVars.get("--radius-xs")).toBe("4px");
    expect(lightVars.get("--radius-control")).toBe("8px");
    expect(lightVars.get("--radius-panel")).toBe("12px");
    expect(lightVars.get("--radius-pill")).toBe("9999px");
    expect(appCssRaw).toMatch(/font-size:\s*16px/);
    expect(appCssRaw).toMatch(/line-height:\s*1\.55/);
    expect(appCssRaw).toMatch(/--color-control-border/);

    // Portail palette en thème sombre + focus recherche + Échap
    const user = userEvent.setup();
    render(<App demoMode initialTheme="dark" />);
    expect(document.documentElement).toHaveAttribute("data-theme", "dark");
    const paletteBtn = screen.getByRole("button", { name: /Palette/i });
    await user.click(paletteBtn);

    const dialog = await screen.findByRole("dialog", { name: /Palette de commandes/i });
    const themedPortal = dialog.closest("[data-theme]");
    expect(themedPortal).toHaveAttribute("data-theme", "dark");
    const search = within(dialog).getByRole("searchbox");
    expect(document.activeElement).toBe(search);

    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });
    expect(document.activeElement).toBe(paletteBtn);
  });

  it("V1-06 & S-01 : Q-20 focus immédiat, divulgation progressive, reprise brouillon après fermeture/réouverture et Recharger", async () => {
    const user = userEvent.setup();
    let draftRev = 0;
    let draftName = "";
    let draftId = "";

    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({ mode: "ready", authority_generation: AUTHORITY_GENERATION }),
        ListProjects: okQuery([{ project_id: PROJECT_A_ID, name: "Atlas", revision: 1 }]),
        ListGoals: okQuery([]),
        GetOverview: () =>
          Promise.resolve(
            okQuery({
              mode: "ready",
              projects_count: 1,
              active_goals_count: 0,
              active_missions_count: 0,
              active_runs_count: 0,
              tasks: [],
              alerts: [],
              guided_setup_drafts: draftId
                ? [
                    {
                      draft_id: draftId,
                      name: draftName || draftId,
                      project_id: PROJECT_A_ID,
                      template_version_id: "template.reconcile-csv@1",
                      state: "draft",
                      revision: draftRev,
                    },
                  ]
                : [],
            }),
          ),
        ListAlerts: okQuery([]),
        ListGuidedTemplates: okQuery([
          { template_id: "template.reconcile-csv", version: 1, mode: "forbidden", status: "ready" },
        ]),
        SearchAutomations: okQuery([]),
        GetGuidedSetupDraft: () =>
          Promise.resolve(
            okQuery({
              draft_id: draftId,
              name: draftName,
              project_id: PROJECT_A_ID,
              template_version_id: "template.reconcile-csv@1",
              revision: draftRev,
              state: "draft",
              content_hash: CONTENT_HASH_1,
            }),
          ),
        GetGuidedSetupValidation: () =>
          Promise.resolve(
            okQuery({
              validation_id: VALIDATION_ID_1,
              draft_id: draftId,
              draft_revision: draftRev,
              content_hash: CONTENT_HASH_1,
              preview_digest: DIGEST_1,
              status: "valid",
              diagnostics: [],
              missing_prerequisites: [],
            }),
          ),
        GetSetupPreview: () =>
          Promise.resolve(
            okQuery({
              draft_id: draftId,
              template_id: "template.reconcile-csv",
              draft_revision: draftRev,
              preview_digest: DIGEST_1,
              planned_effects: ["Création mission mécanique sans StartRun"],
            }),
          ),
      },
      commands: {
        CreateGuidedSetupDraft: ({ command_id, aggregate_id, payload }) => {
          draftId = aggregate_id;
          draftRev = 1;
          if (typeof payload.name === "string") {
            draftName = payload.name;
          }
          return okReceipt(command_id, aggregate_id, 1, `guided-draft:${aggregate_id}`);
        },
        SaveGuidedSetupDraft: ({ command_id, aggregate_id, payload }) => {
          draftRev += 1;
          if (typeof payload.name === "string") {
            draftName = payload.name;
          }
          return okReceipt(command_id, aggregate_id, draftRev, `guided-draft:${aggregate_id}`);
        },
        ValidateGuidedSetup: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, draftRev, `guided-validation:${VALIDATION_ID_1}`),
      },
    });

    render(<OverviewSpace transport={transport} onNavigateSpace={() => {}} />);
    await user.click(screen.getByRole("button", { name: /Préparer une automatisation/i }));

    // Focus immédiat sur le titre du guide + libellé recommandé lisible
    const guideHeading = await screen.findByTestId("q20-guide-heading");
    expect(document.activeElement).toBe(guideHeading);
    expect(screen.getByText("Rapprocher deux fichiers CSV")).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Choisir un modèle" })).toBeInTheDocument();

    const nameInput = screen.getByLabelText(/Nom du brouillon/i);
    await user.type(nameInput, "Rapprochement Q4");
    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));

    // Étape 2 : Sources et critères
    expect(
      await screen.findByRole("heading", { name: "Préparer les données et le résultat" }),
    ).toBeInTheDocument();
    await user.type(
      screen.getByRole("textbox", { name: "Sources (une par ligne)" }),
      "ventes.csv\nfactures.csv",
    );
    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));

    // Étape 3 : Valider
    expect(
      await screen.findByRole("heading", { name: "Contrôle de la procédure et vérification" }),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /^Valider$/i }));

    // Étape 4 : Prévisualiser
    expect(
      await screen.findByRole("heading", { name: "Aperçu avant application" }),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /^Prévisualiser$/i }));

    // Étape 5 : Appliquer la préparation + aide « Le run restera à démarrer »
    expect(
      await screen.findByRole("heading", { name: "Appliquer la préparation" }),
    ).toBeInTheDocument();
    expect(screen.getByText(/Le run restera à démarrer/i)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Appliquer la préparation/i })).toBeEnabled();

    // Fermeture puis réouverture via le panneau Brouillons (Reprendre) : nom, sources, validation et digest intacts !
    await user.click(screen.getByRole("button", { name: /Fermer la préparation/i }));
    expect(screen.queryByTestId("q20-guide-heading")).not.toBeInTheDocument();

    const draftsRegion = screen.getByRole("region", { name: /Tâches et approbations en attente/i });
    const resumeBtn = await within(draftsRegion).findByRole("button", { name: /Reprendre/i });
    await user.click(resumeBtn);

    await screen.findByTestId("q20-guide-heading");
    await user.click(screen.getByRole("button", { name: /Étape 1/i }));
    const restoredNameInput = screen.getByLabelText(/Nom du brouillon/i);
    await waitFor(() => {
      expect(restoredNameInput).toHaveValue("Rapprochement Q4");
    });

    // Modification locale -> bouton « Recharger la version enregistrée » restaure la version enregistrée
    await user.type(restoredNameInput, " brouillon temporaire");
    await user.click(screen.getByRole("button", { name: /Recharger la version enregistrée/i }));
    await waitFor(() => {
      expect(restoredNameInput).toHaveValue("Rapprochement Q4");
    });
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(VALIDATION_ID_1);
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(DIGEST_1);
  });

  it("V1-07 : raccourcis numériques alignés TUI (2=Workspaces, 8=Activity, 0=Settings), ignorés dans les champs, et tiroir de navigation en largeur étroite", () => {
    window.innerWidth = 390;
    const { container } = render(<App demoMode />);

    expect(screen.queryByRole("tablist", { name: "Navigation" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Menu de navigation" }));
    expect(screen.getByRole("tablist", { name: "Navigation" })).toHaveAttribute(
      "aria-orientation",
      "vertical",
    );
    fireEvent.click(screen.getByRole("button", { name: "Fermer le menu" }));

    // Raccourci 2 -> Espaces de travail (aligné TUI parity.rs)
    fireEvent.keyDown(window, { key: "2" });
    expect(screen.getByRole("main", { name: /Espace Espaces de travail/u })).toBeVisible();

    // Raccourci 8 -> Activité
    fireEvent.keyDown(window, { key: "8" });
    expect(screen.getByRole("main", { name: /Espace Activité/u })).toBeVisible();

    // Raccourci 0 -> Paramètres
    fireEvent.keyDown(window, { key: "0" });
    expect(screen.getByRole("main", { name: /Espace Paramètres/u })).toBeVisible();

    // Raccourci 1 -> Vue d'ensemble
    fireEvent.keyDown(window, { key: "1" });
    expect(screen.getByRole("main", { name: /Espace Vue d'ensemble/u })).toBeVisible();

    // Dans un champ texte, textarea, select, CodeMirror ou xterm, taper "2" ne change pas d'onglet !
    const projectInput = screen.getByLabelText(/Nom du projet/i);
    projectInput.focus();
    fireEvent.keyDown(projectInput, { key: "2" });
    expect(screen.getByRole("main", { name: /Espace Vue d'ensemble/u })).toBeVisible();

    const textareaEl = document.createElement("textarea");
    const selectEl = document.createElement("select");
    const cmWrap = document.createElement("div");
    cmWrap.className = "cm-editor";
    const cmInner = document.createElement("div");
    cmWrap.appendChild(cmInner);
    const xtermWrap = document.createElement("div");
    xtermWrap.className = "xterm";
    const xtermInner = document.createElement("div");
    xtermWrap.appendChild(xtermInner);
    container.append(textareaEl, selectEl, cmWrap, xtermWrap);

    for (const target of [textareaEl, selectEl, cmInner, xtermInner]) {
      fireEvent.keyDown(target, { key: "8" });
      expect(screen.getByRole("main", { name: /Espace Vue d'ensemble/u })).toBeVisible();
    }

    // Passage à 1440 px -> aria-orientation vertical
    act(() => {
      window.innerWidth = 1440;
      window.dispatchEvent(new Event("resize"));
    });
    expect(container.querySelector('[role="tablist"]')).toHaveAttribute(
      "aria-orientation",
      "vertical",
    );
  });

  it("S-01 : distingue validation_receipt_id vs validation_id via GetGuidedSetupValidation, invalide les preuves périmées et isole deux brouillons consécutifs", async () => {
    const user = userEvent.setup();
    const DRAFT_A_ID = "00000000-0000-4000-8000-000000000a01";
    const DRAFT_B_ID = "00000000-0000-4000-8000-000000000b02";
    let validationHashForA = CONTENT_HASH_1;
    let draftRevForA = 2;

    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({ mode: "ready", authority_generation: AUTHORITY_GENERATION }),
        ListProjects: okQuery([{ project_id: PROJECT_A_ID, name: "Atlas", revision: 1 }]),
        ListGoals: okQuery([]),
        GetOverview: () =>
          Promise.resolve(
            okQuery({
              mode: "ready",
              projects_count: 1,
              active_goals_count: 0,
              active_missions_count: 0,
              active_runs_count: 0,
              tasks: [],
              alerts: [],
              guided_setup_drafts: [
                {
                  draft_id: DRAFT_A_ID,
                  name: "Brouillon Alpha",
                  project_id: PROJECT_A_ID,
                  template_version_id: "template.reconcile-csv@1",
                  state: "draft",
                  revision: draftRevForA,
                },
                {
                  draft_id: DRAFT_B_ID,
                  name: "Brouillon Beta",
                  project_id: PROJECT_A_ID,
                  template_version_id: "template.supervised-report@1",
                  state: "draft",
                  revision: 1,
                },
              ],
            }),
          ),
        ListAlerts: okQuery([]),
        ListGuidedTemplates: okQuery([
          { template_id: "template.reconcile-csv", version: 1, mode: "forbidden", status: "ready" },
          {
            template_id: "template.supervised-report",
            version: 1,
            mode: "allowed_bounded",
            status: "ready",
          },
        ]),
        SearchAutomations: okQuery([]),
        GetGuidedSetupDraft: ({ payload }) => {
          const targetId = payload.draft_id;
          if (targetId === DRAFT_B_ID) {
            return Promise.resolve(
              okQuery({
                draft_id: DRAFT_B_ID,
                name: "Brouillon Beta",
                project_id: PROJECT_A_ID,
                template_version_id: "template.supervised-report@1",
                revision: 1,
                state: "draft",
                content_hash: CONTENT_HASH_2,
              }),
            );
          }
          return Promise.resolve(
            okQuery({
              draft_id: DRAFT_A_ID,
              name: "Brouillon Alpha",
              project_id: PROJECT_A_ID,
              template_version_id: "template.reconcile-csv@1",
              revision: draftRevForA,
              state: "draft",
              content_hash: CONTENT_HASH_1,
              validation_receipt_id: VALIDATION_RECEIPT_ID,
              preview_hash: DIGEST_1,
              goal: "Objectif Alpha serveur",
              sources: ["alpha_1.csv", "alpha_2.csv"],
            }),
          );
        },
        GetGuidedSetupValidation: ({ payload }) => {
          if (payload.draft_id === DRAFT_B_ID) {
            return Promise.reject(new Error("Validation non exécutée pour Draft B"));
          }
          return Promise.resolve(
            okQuery({
              validation_id: VALIDATION_ID_1,
              draft_id: DRAFT_A_ID,
              draft_revision: draftRevForA,
              content_hash: validationHashForA,
              preview_digest: DIGEST_1,
              status: "valid",
              diagnostics: [],
              missing_prerequisites: [],
            }),
          );
        },
        GetSetupPreview: () =>
          Promise.resolve(
            okQuery({
              draft_id: DRAFT_A_ID,
              template_id: "template.reconcile-csv",
              draft_revision: draftRevForA,
              preview_digest: DIGEST_1,
            }),
          ),
      },
      commands: {
        ApplyGuidedSetup: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, draftRevForA, `guided-application:${aggregate_id}`),
      },
    });

    render(<OverviewSpace transport={transport} onNavigateSpace={() => {}} />);
    const draftsRegion = await screen.findByRole("region", {
      name: /Tâches et approbations en attente/i,
    });
    const resumeButtons = await within(draftsRegion).findAllByRole("button", {
      name: /Reprendre/i,
    });
    expect(resumeButtons).toHaveLength(2);

    // 1. Reprendre Draft A -> lit validation_id réel via GetGuidedSetupValidation (jamais validation_receipt_id!)
    await user.click(resumeButtons[0] as HTMLButtonElement);
    await screen.findByTestId("q20-guide-heading");
    await waitFor(() => {
      expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(VALIDATION_ID_1);
    });
    expect(screen.getByTestId("guided-draft-status-strip")).not.toHaveTextContent(
      VALIDATION_RECEIPT_ID,
    );
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(DIGEST_1);
    expect(screen.getByTestId("q20-other-templates")).toHaveTextContent(
      /Autres gabarits disponibles \(1\)/i,
    );

    await user.click(screen.getByRole("button", { name: /Étape 4 · Lancer/i }));
    const applyBtn = screen.getByRole("button", { name: /Appliquer la préparation/i });
    expect(applyBtn).toBeEnabled();
    await user.click(applyBtn);
    await waitFor(() => {
      expect(transport.commands("ApplyGuidedSetup")).toHaveLength(1);
    });
    expect(transport.commands("ApplyGuidedSetup")[0]?.request.payload).toMatchObject({
      draft_id: DRAFT_A_ID,
      validation_id: VALIDATION_ID_1,
      preview_digest: DIGEST_1,
    });
    expect(transport.commands("ApplyGuidedSetup")[0]?.request.payload).not.toMatchObject({
      validation_id: VALIDATION_RECEIPT_ID,
    });

    // 2. Bascule directe vers Draft B monté : ne fuit ni sourcesText ni goalText ni preuves de Draft A
    const afterApplyButtons = await within(draftsRegion).findAllByRole("button", {
      name: /Reprendre/i,
    });
    await user.click(afterApplyButtons[1] as HTMLButtonElement);
    await user.click(screen.getByRole("button", { name: /Étape 1/i }));
    await waitFor(() => {
      expect(screen.getByLabelText(/Nom du brouillon/i)).toHaveValue("Brouillon Beta");
    });
    expect(screen.getByLabelText(/Objectif du setup guidé/i)).toHaveValue("");
    await user.click(screen.getByRole("button", { name: /Étape 2/i }));
    expect(screen.getByRole("textbox", { name: "Sources (une par ligne)" })).toHaveValue("");
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(
      /Validation requise/i,
    );
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(/Aperçu requis/i);

    // 3. Reprise Draft A avec content_hash périmé sur GetGuidedSetupValidation : efface validation/preview et bloque Apply
    validationHashForA = CONTENT_HASH_2;
    draftRevForA = 3;
    const latestResumeButtons = await within(draftsRegion).findAllByRole("button", {
      name: /Reprendre/i,
    });
    await user.click(latestResumeButtons[0] as HTMLButtonElement);
    await waitFor(() => {
      expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(/rev 3/i);
    });
    expect(screen.getByTestId("guided-draft-status-strip")).not.toHaveTextContent(VALIDATION_ID_1);
    expect(screen.getByTestId("guided-draft-status-strip")).not.toHaveTextContent(DIGEST_1);
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(
      /Validation requise/i,
    );
    await user.click(screen.getByRole("button", { name: /Étape 4 · Lancer/i }));
    expect(
      screen.queryByRole("button", { name: /Appliquer la préparation/i }),
    ).not.toBeInTheDocument();
    expect(transport.commands("ApplyGuidedSetup")).toHaveLength(1);
  });

  it("V1-09 : modification en ligne projet (ReviseProject) et goal (ReviseGoal) avec conservation en cas de RevisionConflict", async () => {
    const user = userEvent.setup();
    let failProjectConflict = true;
    let failGoalConflict = true;
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({ mode: "ready", authority_generation: AUTHORITY_GENERATION }),
        ListProjects: okQuery([
          {
            project_id: PROJECT_A_ID,
            name: "Alpha",
            description: "Premier",
            weight: 1,
            primary_root_path: null,
            sources: [],
            repositories: [],
            revision: 1,
          },
          {
            project_id: PROJECT_B_ID,
            name: "Beta",
            description: "Second",
            weight: 2,
            primary_root_path: "/repos/beta",
            sources: [],
            repositories: [{ repo_id: "repo-beta", root_path: "/repos/beta" }],
            revision: 4,
          },
        ]),
        ListGoals: okQuery([
          {
            goal_id: GOAL_ID,
            project_id: PROJECT_B_ID,
            title: "Goal Beta",
            completion_policy: "human",
            definition_ref: "goal:beta",
            state: "active",
            revision: 2,
          },
        ]),
        GetOverview: okQuery({
          mode: "ready",
          projects_count: 2,
          active_goals_count: 1,
          active_missions_count: 0,
          active_runs_count: 0,
          tasks: [],
          alerts: [],
          guided_setup_drafts: [],
        }),
        ListAlerts: okQuery([]),
      },
      commands: {
        ReviseProject: ({ command_id, aggregate_id }) => {
          if (failProjectConflict) {
            return Promise.reject(
              Object.assign(new Error("RevisionConflict: current=5 expected=4"), {
                code: "RevisionConflict",
                retry_class: "never",
              }),
            );
          }
          return okReceipt(command_id, aggregate_id, 6);
        },
        ReviseGoal: ({ command_id, aggregate_id }) => {
          if (failGoalConflict) {
            return Promise.reject(
              Object.assign(new Error("RevisionConflict: current=3 expected=2"), {
                code: "RevisionConflict",
                retry_class: "never",
              }),
            );
          }
          return okReceipt(command_id, aggregate_id, 3);
        },
      },
    });

    render(<OverviewSpace transport={transport} onNavigateSpace={() => {}} />);
    const projectSelect = await screen.findByRole("combobox", { name: /Projet de l’objectif/i });
    await waitFor(() => {
      expect(projectSelect).toHaveValue("Alpha");
    });

    // Ouvre la révision sur Alpha puis bascule vers Beta : resynchronise sans garder les champs d'Alpha
    await user.click(screen.getByRole("button", { name: /Modifier le nom ou le mandat/i }));
    const editProjectInput = screen.getByLabelText(/Nom mis à jour du projet/i);
    expect(editProjectInput).toHaveValue("Alpha");
    const goalForm = screen.getByRole("form", { name: "Création d’un objectif" });
    await user.click(within(goalForm).getByRole("button", { name: /Afficher les choix/ }));
    await user.click(await screen.findByRole("option", { name: "Beta" }));
    await waitFor(() => {
      expect(editProjectInput).toHaveValue("Beta");
    });

    await user.clear(editProjectInput);
    await user.type(editProjectInput, "Beta V2");
    await user.click(screen.getByRole("button", { name: /Enregistrer projet/i }));

    await waitFor(() => {
      expect(screen.getByTestId("overview-command-feedback")).toHaveTextContent(
        /RevisionConflict/i,
      );
    });
    expect(editProjectInput).toHaveValue("Beta V2");
    expect(
      screen.getByRole("button", { name: /Comparer à la révision relue/i }),
    ).toBeInTheDocument();
    expect(screen.getByTestId("revise-conflict-compare")).toHaveTextContent(
      /Votre saisie projet : « Beta V2 »/i,
    );

    failProjectConflict = false;
    await user.click(screen.getByRole("button", { name: /Enregistrer projet/i }));
    await waitFor(() => {
      expect(transport.commands("ReviseProject")).toHaveLength(2);
    });
    expect(transport.commands("ReviseProject")[1]?.request).toMatchObject({
      project_id: PROJECT_B_ID,
      aggregate_id: PROJECT_B_ID,
      expected_revision: 4,
      payload: {
        name: "Beta V2",
        description: "Second",
        weight: 2,
        primary_root_path: "/repos/beta",
        settings_json: {},
      },
    });

    // RevisionConflict sur ReviseGoal : affiche les champs du goal dans le bandeau compare
    await user.click(screen.getByText("Référence technique du mandat", { selector: "summary" }));
    const goalDefInput = screen.getByLabelText(/Référence définition \/ mandat/i);
    await user.clear(goalDefInput);
    await user.type(goalDefInput, "goal:beta.v2");
    await user.click(screen.getByRole("button", { name: /Enregistrer l’objectif/i }));
    await waitFor(() => {
      expect(screen.getByTestId("revise-conflict-compare")).toHaveTextContent(
        /Votre saisie pour cet objectif « goal:beta\.v2 »/i,
      );
    });
    expect(screen.getByTestId("revise-conflict-compare")).toHaveTextContent(/goal:beta/);

    failGoalConflict = false;
    await user.click(screen.getByRole("button", { name: /Enregistrer l’objectif/i }));
    await waitFor(() => {
      expect(transport.commands("ReviseGoal")).toHaveLength(2);
    });
    expect(transport.commands("ReviseGoal")[1]?.request).toMatchObject({
      project_id: PROJECT_B_ID,
      aggregate_id: GOAL_ID,
      expected_revision: 2,
      payload: {
        definition_ref: "goal:beta.v2",
        completion_policy: "human",
      },
    });
  });

  it("S-02 : file d'approbations lisible + Examiner/Approuver sans ressaisir le digest, et ConfigureGuard conforme", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({
          mode: "ready",
          authority_generation: AUTHORITY_GENERATION,
          revision: 3,
        }),
        ListProjects: okQuery([
          { project_id: PROJECT_A_ID, name: "Atlas", revision: 1 },
          { project_id: PROJECT_B_ID, name: "Zephyr", revision: 2 },
        ]),
        ListProviderProfiles: okQuery({ profiles: [], next_after_profile_id: null }),
        ReadGuardHealth: okQuery({
          guard_mode: "broker_only",
          health_status: "unknown",
          guard_mapping_profile: "none_accepted",
          capabilities: [],
        }),
        ReadPolicySummary: okQuery({
          global_policy: { revision: 1, isolation_mode: "strict" },
          project_policy: null,
          effective_isolation_mode: "strict",
          active_suspensions_count: 0,
          active_revocations_count: 0,
          guard_config: {
            config_id: "default",
            guard_mode: "broker_only",
            transport: "none",
            endpoint: null,
            secret_ref_id: null,
            fallback_policy_ref: null,
            guard_mapping_profile: "none_accepted",
            revision: 2,
          },
        }),
        ReadSettings: okQuery({
          scope_kind: "user",
          scope_id: "default",
          revision: 1,
          execution_pool: {
            max_active_executions: 5,
            control_reserve_mode: "soft",
            control_reserved_units: 1,
            control_burst_limit: 2,
            checkpoint_escalation_s: 60,
            project_weight: 1,
          },
        }),
        GetSecretReferenceStatus: okQuery({
          items: [
            {
              secret_ref_id: "sec-guard-token",
              namespace: "guard",
              purpose: "Jeton AI-Guard",
              status: "active",
              revision: 1,
            },
          ],
        }),
        InspectRecovery: okQuery({
          items: [
            {
              action_id: ACTION_APPROVAL_ID,
              project_id: PROJECT_A_ID,
              scope_key: "connector:write",
              state: "approval_required",
              classification: "external_write",
              reconcile_strategy: "observe_then_decide",
              approval_scope: "google_drive:upload",
              payload_hash: DIGEST_1,
              reason: "Publication externe vers Drive",
              revision: 2,
            },
          ],
        }),
      },
      commands: {
        ResolveActionApproval: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, 3),
        ConfigureGuard: ({ command_id, aggregate_id }) => okReceipt(command_id, aggregate_id, 3),
      },
    });

    render(<SettingsSpace transport={transport} />);
    await user.click(screen.getByRole("tab", { name: "Sécurité & Garde" }));

    // File d'approbations S-02
    const approvalRegion = screen.getByRole("region", { name: /File d'approbations/i });
    expect(await within(approvalRegion).findByText(/^Atlas ·/u)).toBeVisible();
    await user.click(
      within(approvalRegion).getByText("Détails techniques", { selector: "summary" }),
    );
    expect(within(approvalRegion).getByText(`Projet ${PROJECT_A_ID}`)).toBeVisible();
    expect(approvalRegion).toHaveTextContent(/Publication externe vers Drive/i);
    await user.click(within(approvalRegion).getByRole("button", { name: /Examiner/i }));
    expect(approvalRegion).toHaveTextContent(DIGEST_1);

    const approveBtn = within(approvalRegion).getByRole("button", { name: /^Approuver$/i });
    expect(approveBtn).toBeDisabled();
    await user.type(
      within(approvalRegion).getByLabelText(/Motif décision approbation/i),
      "Validation manuelle S-02",
    );
    expect(approveBtn).toBeEnabled();
    await user.click(approveBtn);
    await waitFor(() => {
      expect(transport.commands("ResolveActionApproval")).toHaveLength(1);
    });
    expect(transport.commands("ResolveActionApproval")[0]?.request).toMatchObject({
      project_id: PROJECT_A_ID,
      aggregate_id: ACTION_APPROVAL_ID,
      expected_revision: 2,
      payload: {
        action_id: ACTION_APPROVAL_ID,
        approval_scope: "google_drive:upload",
        payload_digest: DIGEST_1,
        decision: "approve",
        reason: "Validation manuelle S-02",
      },
    });

    // Champs Guard + soumission ConfigureGuard (jamais ext_guard.v1 ; enum GuardTransport canonique)
    await user.click(screen.getByText("Configuration AI-Guard", { selector: "summary" }));
    const transportSelect = screen.getByLabelText(/Transport AI-Guard/i);
    const transportOptionValues = Array.from((transportSelect as HTMLSelectElement).options).map(
      (opt) => opt.value,
    );
    expect(transportOptionValues).toEqual(["none", "https_tls", "https_mtls", "http"]);

    await user.selectOptions(screen.getByLabelText(/Mode AI-Guard/i), "guard_optional");
    await user.selectOptions(transportSelect, "https_tls");
    await user.type(
      screen.getByRole("textbox", { name: "Adresse AI-Guard" }),
      "https://guard.local:8443",
    );
    await user.click(screen.getByRole("combobox", { name: "Référence secret AI-Guard" }));
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: "Jeton AI-Guard" }));
    await user.click(screen.getByRole("combobox", { name: "Politique de repli AI-Guard" }));
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: "Repli local préautorisé" }));

    await user.click(screen.getByRole("button", { name: "Enregistrer la configuration de garde" }));
    await waitFor(() => {
      expect(transport.commands("ConfigureGuard")).toHaveLength(1);
    });
    expect(transport.commands("ConfigureGuard")[0]?.request).toMatchObject({
      project_id: null,
      aggregate_id: AUTHORITY_GENERATION,
      expected_revision: 2,
      payload: {
        config: {
          config_id: "default",
          guard_mode: "guard_optional",
          transport: "https_tls",
          endpoint: "https://guard.local:8443",
          secret_ref_id: "sec-guard-token",
          fallback_policy_ref: "policy.local.fallback.v1",
          guard_mapping_profile: "none_accepted",
        },
      },
    });

    // Sélection explicite de unleash.guard_mapping.approval_v1 + transport http
    await user.selectOptions(transportSelect, "http");
    await user.selectOptions(
      screen.getByRole("combobox", { name: "Traitement des approbations AI-Guard" }),
      "unleash.guard_mapping.approval_v1",
    );
    await user.click(screen.getByRole("button", { name: "Enregistrer la configuration de garde" }));
    await waitFor(() => {
      expect(transport.commands("ConfigureGuard")).toHaveLength(2);
    });
    expect(transport.commands("ConfigureGuard")[1]?.request.payload).toMatchObject({
      config: {
        transport: "http",
        guard_mapping_profile: "unleash.guard_mapping.approval_v1",
      },
    });
  });

  it("S-03 : connecteurs filtrent connectors/connector_auth, lient target_id sur ConnectAccount et BeginSecretImport supporte le preset connecteur", async () => {
    const user = userEvent.setup();
    const EXISTING_NOTION_ACC_ID = "00000000-0000-4000-8000-000000000901";
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([
          { project_id: PROJECT_A_ID, name: "Atlas", revision: 1 },
          { project_id: PROJECT_B_ID, name: "Zephyr", revision: 1 },
        ]),
        ListProviderProfiles: okQuery({ profiles: [], next_after_profile_id: null }),
        ListConnectorAccounts: okQuery({
          accounts: [
            {
              account_id: EXISTING_NOTION_ACC_ID,
              provider: "notion",
              client_profile: "internal_token",
              secret_ref_id: "sec-notion-1",
              consented_scopes: ["read:metadata", "read:content"],
              status: "active",
              revision: 2,
            },
          ],
          next_cursor: null,
        }),
        ListAssignments: okQuery({ items: [], next_cursor: null }),
        GetSecretReferenceStatus: okQuery({
          items: [
            {
              secret_ref_id: "sec-openai-only",
              namespace: "providers.openai",
              purpose: "api_key",
              target_kind: "provider_profile",
              target_id: "00000000-0000-4000-8000-000000000991",
              status: "active",
              revision: 1,
            },
            {
              secret_ref_id: "sec-notion-new",
              namespace: "connectors",
              purpose: "connector_auth",
              target_kind: "connector",
              target_id: NOTION_ACCOUNT_TARGET_ID,
              status: "active",
              revision: 1,
            },
            {
              secret_ref_id: "sec-notion-1",
              namespace: "connectors",
              purpose: "connector_auth",
              target_kind: "connector",
              target_id: EXISTING_NOTION_ACC_ID,
              status: "active",
              revision: 1,
            },
          ],
        }),
      },
      commands: {
        ConnectAccount: ({ command_id, aggregate_id }) => okReceipt(command_id, aggregate_id, 1),
        BeginSecretImport: ({ command_id, aggregate_id }) => okReceipt(command_id, aggregate_id, 1),
      },
    });

    const { unmount } = render(<ConnectorsSpace transport={transport} />);
    const accountsRegion = await screen.findByRole("region", { name: /Comptes documentaires/i });
    const statusBadge = await within(accountsRegion).findByText(/Actif · lecture/i);
    expect(statusBadge).toHaveAttribute("data-tone", "success");
    const accountDetails = within(accountsRegion).getByText("Détails techniques du compte", {
      selector: "summary",
    });
    expect(within(accountsRegion).getByText("read:metadata, read:content")).not.toBeVisible();
    await user.click(accountDetails);
    expect(within(accountsRegion).getByText("read:metadata, read:content")).toBeVisible();

    expect(screen.getByRole("combobox", { name: "Projet cible des portées" })).toHaveValue("Atlas");

    // Sélection Notion -> filtre les refs non-connecteur (sec-openai-only exclu) et lie aggregate_id = target_id
    await user.click(
      within(accountsRegion).getByText("Ajouter un compte", { selector: "summary" }),
    );
    await user.click(screen.getByRole("combobox", { name: "Fournisseur documentaire" }));
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: "Notion" }));
    const secretSelect = screen.getByRole("combobox", { name: "Référence de secret Notion" });
    await user.click(secretSelect);
    await user.keyboard("{ArrowDown}");
    const secretChoices = await screen.findByRole("listbox");
    expect(within(secretChoices).getAllByRole("option")).toHaveLength(2);
    expect(within(secretChoices).queryByText("sec-notion-new")).toBeNull();
    await user.click(within(secretChoices).getByText("Nouveau compte Notion"));
    await user.click(screen.getByRole("button", { name: "Connecter avec la référence" }));
    await waitFor(() => {
      expect(transport.commands("ConnectAccount")).toHaveLength(1);
    });
    const notionRequest = transport.commands("ConnectAccount")[0]?.request;
    expect(notionRequest?.aggregate_id).toBe(NOTION_ACCOUNT_TARGET_ID);
    expect(notionRequest?.expected_revision).toBe(0);
    expect(notionRequest?.payload).toMatchObject({
      provider: "notion",
      auth_mode: "secret_ref",
      client_profile: "internal_token",
      secret_ref_id: "sec-notion-new",
    });
    expect(notionRequest?.payload).not.toHaveProperty("pkce", true);
    expect(notionRequest?.payload).not.toHaveProperty("account_id");

    // Reconnexion sur compte existant : expected_revision=2 et account_id explicite
    await user.click(secretSelect);
    await user.keyboard("{ArrowDown}");
    const refs = await screen.findByRole("listbox");
    await user.click(within(refs).getByText("Compte Notion existant"));
    await user.click(screen.getByRole("button", { name: "Connecter avec la référence" }));
    await waitFor(() => {
      expect(transport.commands("ConnectAccount")).toHaveLength(2);
    });
    expect(transport.commands("ConnectAccount")[1]?.request).toMatchObject({
      aggregate_id: EXISTING_NOTION_ACC_ID,
      expected_revision: 2,
      payload: {
        provider: "notion",
        auth_mode: "secret_ref",
        secret_ref_id: "sec-notion-1",
        account_id: EXISTING_NOTION_ACC_ID,
      },
    });
    unmount();

    // SettingsSpace -> BeginSecretImport preset connecteur (namespace=connectors, purpose=connector_auth, target_kind=connector)
    render(<SettingsSpace transport={transport} />);
    await user.click(screen.getByRole("tab", { name: "Sécurité & Garde" }));
    await user.click(screen.getByRole("button", { name: "Coffre de secrets" }));
    const secretTypeCombo = screen.getByRole("combobox", { name: "Type de secret" });
    await user.clear(secretTypeCombo);
    await user.type(secretTypeCombo, "Connecteur");
    await user.click(await screen.findByRole("option", { name: /Connecteur/i }));
    await user.click(screen.getByText("Paramètres avancés de l’import", { selector: "summary" }));
    const targetInput = screen.getByRole("textbox", { name: "Identifiant du compte" });
    await user.clear(targetInput);
    await user.type(targetInput, NOTION_ACCOUNT_TARGET_ID);
    await user.click(screen.getByRole("button", { name: "Importer un secret" }));
    await waitFor(() => {
      expect(transport.commands("BeginSecretImport")).toHaveLength(1);
    });
    expect(transport.commands("BeginSecretImport")[0]?.request).toMatchObject({
      aggregate_id: NOTION_ACCOUNT_TARGET_ID,
      expected_revision: 0,
      payload: {
        namespace: "connectors",
        purpose: "connector_auth",
        secret_kind: "bearer_token",
        target_kind: "connector",
        target_id: NOTION_ACCOUNT_TARGET_ID,
      },
    });
  });
});
