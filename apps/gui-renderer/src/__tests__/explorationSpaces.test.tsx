// SPDX-License-Identifier: Apache-2.0

import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { ProjectContext } from "../ipc/projectContext";
import type { CommandReceipt, QueryResponse } from "../ipc/types";
import { ConnectorsSpace } from "../spaces/ConnectorsSpace";
import { KnowledgeSpace } from "../spaces/KnowledgeSpace";
import { ReportsSpace } from "../spaces/ReportsSpace";
import { StudioSpace } from "../spaces/StudioSpace";
import { WorkspacesSpace } from "../spaces/WorkspacesSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT = "00000000-0000-4000-8000-000000000311";
const MISSION = "00000000-0000-4000-8000-000000000312";
const RUN = "00000000-0000-4000-8000-000000000313";
const REPORT = "00000000-0000-4000-8000-000000000314";
const STREAM = "00000000-0000-4000-8000-000000000315";
const DISCOVERY = "00000000-0000-4000-8000-000000000316";
const COMPARE = "00000000-0000-4000-8000-000000000317";
const WORKTREE = "00000000-0000-4000-8000-000000000318";
const HEAD = "a".repeat(40);
const TARGET = "b".repeat(40);
const watermark = { stream_id: STREAM, sequence: 7 };

function result(value: unknown): QueryResponse {
  return { request_id: STREAM, watermark, result: value };
}

function completed(commandId: string, aggregateId: string, revision: number): CommandReceipt {
  return {
    receipt_id: STREAM,
    command_id: commandId,
    aggregate_id: aggregateId,
    new_revision: revision,
    state: "completed",
    result_ref: null,
    event_cursor: watermark,
    accepted_at: "2026-12-04T20:00:00Z",
    operation_id: null,
  };
}

describe("Exploration et configuration guidées", () => {
  it("montre l’état réel de l’index et garde la découverte à la demande", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([{ project_id: PROJECT, name: "Atlas" }]),
        SearchKnowledge: result({
          coverage_status: "partial",
          freshness_status: "stale",
          items: [
            {
              entry_id: "a1",
              title: "Guide Atlas",
              kind: "document",
              freshness: "stale",
              provenance: { source_ref: "source:guide", source_kind: "source_snapshot" },
            },
          ],
        }),
        BrowseResources: result({ items: [] }),
      },
    });
    render(<KnowledgeSpace transport={transport} />);
    expect(await screen.findByText("Index à actualiser")).toBeVisible();
    expect(screen.getByText("Guide Atlas")).toBeVisible();
    expect(screen.getByText(/source:guide/)).not.toBeVisible();
    const discover = screen.getByText("Découvrir une ressource", { selector: "summary" });
    await user.click(discover);
    expect(screen.getByLabelText("Objectif")).toBeVisible();
  });

  it("explique l’indisponibilité de l’index quand la couverture renvoyée est indisponible", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([{ project_id: PROJECT, name: "Atlas" }]),
        SearchKnowledge: result({ coverage_status: "unavailable", items: [] }),
        BrowseResources: result({ items: [] }),
      },
    });
    render(<KnowledgeSpace transport={transport} />);
    expect(await screen.findByText("Index indisponible")).toBeVisible();
    expect(screen.getByText("La recherche sera disponible quand l’index sera prêt.")).toBeVisible();
  });

  it("crée un rapport depuis l'état vide sans exposer de formulaire d'export", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([{ project_id: PROJECT, name: "Atlas" }]),
        ListReports: result({ items: [] }),
      },
      commands: {
        CreateReportSnapshot: ({ command_id, aggregate_id }) =>
          completed(command_id, aggregate_id, 1),
      },
    });
    render(<ReportsSpace transport={transport} />);
    expect(await screen.findByText("Aucun rapport pour ce projet.")).toBeVisible();
    expect(screen.queryByLabelText("Format d’export")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Créer un rapport" }));
    expect(transport.commands("CreateReportSnapshot")[0]?.request).toMatchObject({
      project_id: PROJECT,
      payload: { scope: "project" },
    });
  });

  it("compare les deux rapports choisis et affiche les écarts observés", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([{ project_id: PROJECT, name: "Atlas" }]),
        ListReports: result({
          items: [
            { report_id: REPORT, title: "Lundi", status: "complete", scope: "project" },
            { report_id: COMPARE, title: "Mardi", status: "partial_unknown", scope: "project" },
          ],
        }),
        GetReportSnapshot: result({
          title: "Rapport projet",
          scope: "project",
          status: "complete",
          rows: [],
        }),
        CompareReports: result({
          entries: [
            {
              key: "Vérifications",
              summary: "Source retirée",
              left_verdict: "Observé",
              right_verdict: "Incertain",
            },
          ],
        }),
      },
    });
    render(<ReportsSpace transport={transport} />);
    await user.click(
      await screen.findByText("Comparer avec un autre rapport", { selector: "summary" }),
    );
    await user.click(screen.getByRole("combobox", { name: "Rapport de comparaison" }));
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: /Mardi/ }));
    expect(await screen.findByText("Source retirée")).toBeVisible();
    expect(transport.queries("CompareReports")[0]?.request).toMatchObject({
      project_id: PROJECT,
      payload: { left_report_id: REPORT, right_report_id: COMPARE },
    });
  });

  it("présente la création de compétence comme une action puis utilise la dernière révision observée", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        SearchSkills: result([]),
        SearchRoles: result([]),
        SearchKnowledge: result({
          items: [
            {
              entry_id: DISCOVERY,
              title: "create",
              provenance: { source_kind: "discovery_receipt" },
            },
          ],
        }),
      },
      commands: {
        CreateSkillDraft: ({ command_id, aggregate_id }) => completed(command_id, aggregate_id, 1),
        ValidateSkill: ({ command_id, aggregate_id }) => completed(command_id, aggregate_id, 2),
        PublishSkillVersion: ({ command_id, aggregate_id }) =>
          completed(command_id, aggregate_id, 3),
      },
    });
    render(<StudioSpace transport={transport} projectId={PROJECT} />);
    const editor = screen.getByText("Nouvelle compétence", { selector: "summary" });
    expect(screen.getByLabelText("Consignes")).not.toBeVisible();
    await user.click(editor);
    await user.click(screen.getByRole("button", { name: "Créer le brouillon" }));
    await user.click(screen.getByRole("button", { name: "Vérifier le brouillon" }));
    await user.click(screen.getByRole("combobox", { name: "Reçu de découverte" }));
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: "Création consignée" }));
    await user.click(screen.getByRole("button", { name: "Publier la compétence" }));
    expect(transport.commands("PublishSkillVersion")[0]?.request).toMatchObject({
      expected_revision: 2,
      payload: { discovery_receipt_id: DISCOVERY },
    });
  });

  it("conserve l’association d’un rôle après un filtre du registre", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        SearchSkills: ({ payload }) =>
          result({
            items:
              payload.query === ""
                ? [{ id: "skill.relecture", version: 1, status: "published" }]
                : [],
          }),
        SearchRoles: result([]),
        SearchKnowledge: result({ items: [] }),
      },
      commands: {
        CreateRoleDraft: ({ command_id, aggregate_id }) => completed(command_id, aggregate_id, 1),
      },
    });
    render(<StudioSpace transport={transport} projectId={PROJECT} />);
    await screen.findByText("skill.relecture", { selector: "strong" });
    await user.click(screen.getByText("Nouveau rôle", { selector: "summary" }));
    const roleSkill = screen.getByRole("combobox", { name: "Compétence associée" });
    await user.click(roleSkill);
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: "skill.relecture" }));
    await user.type(
      screen.getByRole("combobox", { name: "Rechercher une compétence ou un rôle" }),
      "autre terme",
    );
    await user.keyboard("{Escape}");
    expect(await screen.findByText("Aucune compétence correspondante.")).toBeVisible();
    expect(roleSkill).toHaveValue("skill.relecture");
    await user.click(screen.getByRole("button", { name: "Créer le brouillon de rôle" }));
    const rolePayload = transport.commands("CreateRoleDraft")[0]?.request.payload as Record<
      string,
      unknown
    >;
    expect(rolePayload).toMatchObject({
      skills: ["skill.relecture"],
    });
    expect(typeof rolePayload.content).toBe("string");
    const parsedRoleDoc = JSON.parse(String(rolePayload.content)) as Record<string, unknown>;
    expect(parsedRoleDoc).toMatchObject({
      schema_version: "unleash.role.v1",
      role_id: "role.verifier",
      level: "N",
    });
  });

  it("UX-M74-02 & BUG-M74-01 : permet de choisir le niveau hiérarchique N+2 dans Nouveau rôle, résout la clé canonique de compétence et émet un document unleash.role.v1", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        SearchSkills: result({
          items: [
            {
              id: "skill.asterive.dora",
              version: 1,
              status: "published",
              scope_kind: "project",
              namespace: PROJECT,
            },
          ],
        }),
        SearchRoles: result([]),
        SearchKnowledge: result({ items: [] }),
      },
      commands: {
        CreateRoleDraft: ({ command_id, aggregate_id }) => completed(command_id, aggregate_id, 1),
      },
    });
    render(<StudioSpace transport={transport} projectId={PROJECT} />);
    await screen.findByText("skill.asterive.dora", { selector: "strong" });
    await user.click(screen.getByText("Nouveau rôle", { selector: "summary" }));
    const levelCombo = screen.getByRole("combobox", { name: "Niveau hiérarchique" });
    await user.click(levelCombo);
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: /N\+2/i }));
    const skillCombo = screen.getByRole("combobox", { name: "Compétence associée" });
    await user.click(skillCombo);
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: "skill.asterive.dora" }));
    await user.click(screen.getByRole("button", { name: "Créer le brouillon de rôle" }));
    const payload = transport.commands("CreateRoleDraft")[0]?.request.payload as Record<
      string,
      unknown
    >;
    expect(payload.skills).toEqual([`skill:project:${PROJECT}:skill.asterive.dora@1`]);
    const doc = JSON.parse(String(payload.content)) as Record<string, unknown>;
    expect(doc).toMatchObject({
      schema_version: "unleash.role.v1",
      level: "N+2",
      scope: { kind: "project", owner_id: PROJECT },
    });
  });

  it("sélectionne l’exécution réelle et observe l’empreinte de sa branche cible", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([
          {
            project_id: PROJECT,
            name: "Atlas",
            repositories: [{ repo_id: "atlas", root_path: "/repos/atlas", default_branch: "main" }],
          },
        ]),
        ListWorkspaces: result([]),
        ListMissions: result([
          { mission_id: MISSION, title: "Montée de version", state: "active" },
        ]),
        ListRuns: result({
          items: [
            {
              run_id: COMPARE,
              mission_id: MISSION,
              workflow_version_id: "wf.release@1",
              state: "prepared",
              purpose: "operational",
            },
            {
              run_id: RUN,
              mission_id: MISSION,
              workflow_version_id: "wf.release@1",
              state: "running",
              purpose: "operational",
            },
          ],
        }),
        ReadPolicySummary: result({
          global_policy: { policy_version: "global-1" },
          project_policy: { policy_version: "release-3" },
        }),
        ListWorktrees: result({
          object_format: "sha1",
          coverage: { status: "complete" },
          items: [
            {
              path: "/repos/atlas-work",
              branch_ref: "refs/heads/topic",
              head_oid: { format: "sha1", hex: HEAD },
              dirty: "clean",
            },
            {
              path: "/repos/atlas",
              branch_ref: "refs/heads/main",
              head_oid: { format: "sha1", hex: TARGET },
              dirty: "clean",
            },
          ],
        }),
        GetWorkspaceDiff: result({}),
      },
      commands: {
        PrepareIntegration: ({ command_id, aggregate_id }) =>
          completed(command_id, aggregate_id, 1),
      },
    });
    render(<WorkspacesSpace transport={transport} />);
    const prepare = await screen.findByText("Préparer une intégration", { selector: "summary" });
    await user.click(prepare);
    await waitFor(() => {
      expect(screen.getByRole("combobox", { name: "Exécution du workflow" })).toHaveValue(
        "Montée de version",
      );
    });
    expect(screen.getByLabelText("OID cible attendu")).not.toBeVisible();
    await user.click(screen.getByRole("button", { name: "Préparer l’intégration" }));
    expect(transport.commands("PrepareIntegration")[0]?.request.payload).toMatchObject({
      repo_id: "atlas",
      mission_id: MISSION,
      workflow_run_id: RUN,
      source_oid: { format: "sha1", hex: HEAD },
      target_ref: "refs/heads/main",
      expected_target_oid: { format: "sha1", hex: TARGET },
      policy_version: "release-3",
    });
  });

  it("BUG-M58-04 : publie l’intégration avec le candidate_id issu de result_ref plutôt que attempt_id", async () => {
    const user = userEvent.setup();
    const CANDIDATE = "00000000-0000-4000-8000-000000000399";
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([
          {
            project_id: PROJECT,
            name: "Atlas",
            repositories: [{ repo_id: "atlas", root_path: "/repos/atlas", default_branch: "main" }],
          },
        ]),
        ListWorkspaces: result([]),
        ListMissions: result([
          { mission_id: MISSION, title: "Montée de version", state: "active" },
        ]),
        ListRuns: result({
          items: [
            {
              run_id: RUN,
              mission_id: MISSION,
              workflow_version_id: "wf.release@1",
              state: "running",
              purpose: "operational",
            },
          ],
        }),
        ReadPolicySummary: result({
          project_policy: { policy_version: "release-3" },
        }),
        ListWorktrees: result({
          object_format: "sha1",
          coverage: { status: "complete" },
          items: [
            {
              path: "/repos/atlas-work",
              branch_ref: "refs/heads/topic",
              head_oid: { format: "sha1", hex: HEAD },
              dirty: "clean",
            },
            {
              path: "/repos/atlas",
              branch_ref: "refs/heads/main",
              head_oid: { format: "sha1", hex: TARGET },
              dirty: "clean",
            },
          ],
        }),
        GetWorkspaceDiff: result({}),
      },
      commands: {
        PrepareIntegration: ({ command_id, aggregate_id }) => ({
          ...completed(command_id, aggregate_id, 1),
          result_ref: `integration-candidate:${CANDIDATE}`,
        }),
        PublishIntegration: ({ command_id, aggregate_id }) =>
          completed(command_id, aggregate_id, 2),
      },
    });
    render(<WorkspacesSpace transport={transport} />);
    await user.click(await screen.findByText("Préparer une intégration", { selector: "summary" }));
    await waitFor(() => {
      expect(screen.getByRole("combobox", { name: "Exécution du workflow" })).toHaveValue(
        "Montée de version",
      );
    });
    await user.click(screen.getByRole("button", { name: "Préparer l’intégration" }));
    const publishBtn = await screen.findByRole("button", { name: "Publier l’intégration" });
    await user.click(publishBtn);
    expect(transport.commands("PublishIntegration")).toHaveLength(1);
    expect(transport.commands("PublishIntegration")[0]?.request.aggregate_id).toBe(CANDIDATE);
  });

  it("suit la copie choisie dans le bandeau même hors de la page Git courante", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([
          {
            project_id: PROJECT,
            name: "Atlas",
            repositories: [{ repo_id: "atlas", root_path: "/repos/atlas" }],
          },
        ]),
        ListWorkspaces: result([]),
        ListWorktrees: result({
          items: [{ path: "/repos/atlas", branch_ref: "refs/heads/main", dirty: "clean" }],
        }),
        GetWorktree: result({
          worktree_id: WORKTREE,
          repo_id: "atlas",
          canonical_path: "/repos/atlas-selected",
          branch_ref: "refs/heads/selection",
          head_oid: { format: "sha1", hex: HEAD },
          dirty: false,
          state: "active",
          revision: 3,
        }),
        GetWorkspaceDiff: result({}),
        SearchKnowledge: result({ items: [] }),
        BrowseResources: result({ items: [] }),
      },
    });
    const context = {
      projectId: PROJECT,
      setProjectId: vi.fn(),
      workspace: {
        id: "ws-selected",
        projectId: PROJECT,
        repoId: "atlas",
        worktreeId: WORKTREE,
        rootPath: "/repos/atlas-selected",
      },
    };
    const { rerender } = render(
      <ProjectContext.Provider value={context}>
        <WorkspacesSpace transport={transport} />
      </ProjectContext.Provider>,
    );
    expect(await screen.findByDisplayValue("selection")).toBeVisible();
    expect(transport.queries("GetWorktree")[0]?.request.payload).toMatchObject({
      repo_id: "atlas",
      worktree_id: WORKTREE,
    });
    expect(transport.queries("GetWorkspaceDiff")[0]?.request.payload).toMatchObject({
      repo_id: "atlas",
      worktree_id: WORKTREE,
    });
    transport.clearCalls();
    rerender(
      <ProjectContext.Provider value={context}>
        <KnowledgeSpace transport={transport} />
      </ProjectContext.Provider>,
    );
    await waitFor(() => {
      const diffs = transport.queries("GetWorkspaceDiff");
      expect(diffs.length).toBeGreaterThan(0);
      for (const diff of diffs) {
        expect(diff.request.payload).toMatchObject({ repo_id: "atlas", worktree_id: WORKTREE });
      }
    });
  });

  it("BUG-M58-08 : après RetireWorktree, ne rappelle jamais GetWorkspaceDiff sur la copie retirée (zéro 502)", async () => {
    const user = userEvent.setup();
    let retired = false;
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([
          {
            project_id: PROJECT,
            name: "Atlas",
            repositories: [{ repo_id: "atlas", root_path: "/repos/atlas", default_branch: "main" }],
          },
        ]),
        ListWorkspaces: () =>
          result([
            {
              workspace_id: "ws-cleanup",
              kind: "git_worktree",
              repo_id: "atlas",
              worktree_id: WORKTREE,
              root_path: "/repos/atlas-cleanup",
              status: retired ? "retired" : "active",
            },
          ]),
        ListWorktrees: () =>
          result({
            object_format: "sha1",
            coverage: { status: "complete" },
            items: retired
              ? [
                  {
                    path: "/repos/atlas",
                    branch_ref: "refs/heads/main",
                    head_oid: { format: "sha1", hex: TARGET },
                    dirty: "clean",
                    ownership: "external",
                  },
                ]
              : [
                  {
                    path: "/repos/atlas-cleanup",
                    branch_ref: "refs/heads/feat/cleanup",
                    head_oid: { format: "sha1", hex: HEAD },
                    dirty: "clean",
                    ownership: "managed",
                  },
                  {
                    path: "/repos/atlas",
                    branch_ref: "refs/heads/main",
                    head_oid: { format: "sha1", hex: TARGET },
                    dirty: "clean",
                    ownership: "external",
                  },
                ],
          }),
        GetWorktree: () =>
          result({
            worktree_id: WORKTREE,
            repo_id: "atlas",
            canonical_path: "/repos/atlas-cleanup",
            state: retired ? "retired" : "active",
            revision: retired ? 2 : 1,
          }),
        GetWorkspaceDiff: result({}),
      },
      commands: {
        RetireWorktree: ({ command_id, aggregate_id }) => {
          retired = true;
          return completed(command_id, aggregate_id, 2);
        },
      },
    });

    render(<WorkspacesSpace transport={transport} />);
    const retireSummary = await screen.findByText("Retirer la copie gérée", {
      selector: "summary",
    });
    await user.click(retireSummary);
    const retireBtn = await screen.findByRole("button", { name: "Retirer cette copie" });
    await waitFor(() => {
      expect(retireBtn).toBeEnabled();
    });

    transport.clearCalls();
    await user.click(retireBtn);
    await waitFor(() => {
      expect(transport.commands("RetireWorktree")).toHaveLength(1);
    });
    await waitFor(() => {
      expect(transport.queries("GetWorkspaceDiff").length).toBeGreaterThanOrEqual(1);
    });
    for (const diffCall of transport.queries("GetWorkspaceDiff")) {
      expect(diffCall.request.payload).not.toHaveProperty("worktree_id", WORKTREE);
    }
  });

  it("UX-M58-14 : masque le bouton Utiliser cet espace sur une copie Git déjà retirée", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([
          {
            project_id: PROJECT,
            name: "Atlas",
            repositories: [{ repo_id: "atlas", root_path: "/repos/atlas", default_branch: "main" }],
          },
        ]),
        ListWorkspaces: result([
          {
            workspace_id: "ws-retired",
            kind: "git_worktree",
            repo_id: "atlas",
            worktree_id: WORKTREE,
            root_path: "/repos/atlas-retired",
            status: "retired",
          },
          {
            workspace_id: "ws-active",
            kind: "git_worktree",
            repo_id: "atlas",
            worktree_id: null,
            root_path: "/repos/atlas",
            status: "active",
          },
        ]),
        ListWorktrees: result({
          object_format: "sha1",
          coverage: { status: "complete" },
          items: [
            {
              path: "/repos/atlas",
              branch_ref: "refs/heads/main",
              head_oid: { format: "sha1", hex: TARGET },
              dirty: "clean",
              ownership: "external",
            },
          ],
        }),
        GetWorkspaceDiff: result({}),
      },
    });
    const context = {
      projectId: PROJECT,
      setProjectId: () => {},
      workspace: null,
      setWorkspace: () => {},
    };
    render(
      <ProjectContext.Provider value={context}>
        <WorkspacesSpace transport={transport} />
      </ProjectContext.Provider>,
    );
    expect(await screen.findByText("atlas-retired", { selector: "strong" })).toBeVisible();
    const retiredCard = screen.getByText("atlas-retired", { selector: "strong" }).closest("li");
    const activeCard = screen.getByText("atlas", { selector: "strong" }).closest("li");
    expect(retiredCard).not.toBeNull();
    expect(activeCard).not.toBeNull();
    if (!retiredCard || !activeCard) return;
    expect(within(retiredCard).queryByRole("button", { name: "Utiliser cet espace" })).toBeNull();
    expect(within(activeCard).getByRole("button", { name: "Utiliser cet espace" })).toBeVisible();
  });

  it("propose l’ajout d’un compte et réserve ses références au détail technique", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListConnectorAccounts: result([
          {
            account_id: REPORT,
            provider: "google_drive",
            status: "active",
            consented_scopes: ["drive.readonly"],
            client_profile: "ovpt_official",
          },
        ]),
        ListAssignments: result([]),
        GetSecretReferenceStatus: result([]),
      },
    });
    render(<ConnectorsSpace transport={transport} projectId={PROJECT} />);
    const accounts = screen.getByRole("region", { name: "Comptes documentaires connectés" });
    expect(await within(accounts).findByText("Google Drive")).toBeVisible();
    expect(within(accounts).getByText(REPORT)).not.toBeVisible();
    expect(
      screen.getByLabelText("Fournisseur documentaire", { selector: "input" }),
    ).not.toBeVisible();
    await user.click(screen.getByText("Ajouter un compte", { selector: "summary" }));
    await waitFor(() => {
      expect(screen.getByRole("combobox", { name: "Fournisseur documentaire" })).toBeVisible();
    });
  });

  it("accumule les autorisations choisies dans la demande de connexion", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListConnectorAccounts: result([
          {
            account_id: REPORT,
            provider: "google_drive",
            status: "active",
            consented_scopes: ["read:metadata", "read:content"],
            client_profile: "ovpt_official",
          },
        ]),
        ListAssignments: result([]),
        GetSecretReferenceStatus: result([]),
      },
      commands: {
        ConnectAccount: ({ command_id, aggregate_id }) => completed(command_id, aggregate_id, 1),
      },
    });
    render(<ConnectorsSpace transport={transport} projectId={PROJECT} />);
    await screen.findByText("Google Drive", { selector: "strong" });
    await user.click(screen.getByText("Ajouter un compte", { selector: "summary" }));
    await user.click(screen.getByText("Options d’authentification", { selector: "summary" }));
    const scopeChoice = screen.getByRole("combobox", { name: "Ajouter une autorisation connue" });
    await user.click(scopeChoice);
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: "Lire les métadonnées" }));
    await user.click(scopeChoice);
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: "Lire le contenu" }));
    await user.click(screen.getByRole("button", { name: "Connecter le compte" }));
    expect(transport.commands("ConnectAccount")[0]?.request.payload).toMatchObject({
      provider: "google_drive",
      auth_mode: "oauth_pkce",
      pkce: true,
      requested_scopes: ["read:metadata", "read:content"],
    });
  });
});
