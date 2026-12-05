// SPDX-License-Identifier: Apache-2.0

import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { ProjectContext } from "../ipc/projectContext";
import type { CommandReceipt, QueryResponse } from "../ipc/types";
import { KnowledgeSpace } from "../spaces/KnowledgeSpace";
import { ConnectorsSpace } from "../spaces/ConnectorsSpace";
import { WorkspacesSpace } from "../spaces/WorkspacesSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT = "00000000-0000-4000-8000-000000000311";
const STREAM = "00000000-0000-4000-8000-000000000315";
const watermark = { stream_id: STREAM, sequence: 7 };
const result = (value: unknown): QueryResponse => ({
  request_id: STREAM,
  watermark,
  result: value,
});
const completed = (commandId: string, aggregateId: string): CommandReceipt => ({
  receipt_id: STREAM,
  command_id: commandId,
  aggregate_id: aggregateId,
  new_revision: 1,
  state: "completed",
  result_ref: null,
  event_cursor: watermark,
  accepted_at: "2026-12-05T05:00:00Z",
  operation_id: null,
});

describe("REQ-UI-002/009 — exploration V2", () => {
  it("décrit le dépôt absent dans l’espace sélectionné sans nier les dépôts du projet", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([
          {
            project_id: PROJECT,
            name: "Atlas",
            repositories: [{ repo_id: "atlas", root_path: "/repos/atlas", default_branch: "main" }],
          },
        ]),
        SearchKnowledge: result({ items: [] }),
        BrowseResources: result({ items: [] }),
      },
    });
    render(
      <ProjectContext.Provider
        value={{
          projectId: PROJECT,
          setProjectId: () => undefined,
          workspace: {
            id: STREAM,
            projectId: PROJECT,
            repoId: null,
            worktreeId: null,
            rootPath: "/repos/documents",
          },
        }}
      >
        <KnowledgeSpace transport={transport} />
      </ProjectContext.Provider>,
    );
    expect(await screen.findByText("Aucun dépôt Git dans la sélection actuelle.")).toBeVisible();
    expect(transport.queries("ListWorktrees")).toHaveLength(0);
  });
  it("relit une révision concurrente du projet en gardant le chemin saisi avant une nouvelle adoption", async () => {
    const user = userEvent.setup();
    let revision = 2;
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([{ project_id: PROJECT, name: "Atlas" }]),
        GetProject: () =>
          result({
            project_id: PROJECT,
            name: "Atlas",
            description: "",
            weight: 1,
            revision,
            primary_root_path: null,
            sources:
              revision === 2
                ? []
                : [
                    {
                      kind: "directory",
                      path_or_uri: "/repos/concurrent",
                      label: "concurrent",
                      read_only: true,
                    },
                  ],
            repositories: [],
            settings_json: {},
          }),
        ListWorkspaces: result({ items: [] }),
      },
      commands: {
        ReviseProject: () => {
          revision = 3;
          throw Object.assign(new Error("Le projet a changé"), { code: "RevisionConflict" });
        },
      },
    });
    render(<WorkspacesSpace transport={transport} />);
    await user.click(await screen.findByRole("button", { name: "Ajouter un espace de travail" }));
    const path = await screen.findByRole("combobox", { name: "Chemin du dossier" });
    await user.type(path, "/repos/nouveau");
    await user.keyboard("{Escape}");
    await user.click(screen.getByRole("button", { name: "Enregistrer cet espace" }));
    expect(await screen.findByText(/Le projet a changé/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Relire la configuration du projet" }));
    expect(path).toHaveValue("/repos/nouveau");
    await user.click(await screen.findByRole("button", { name: "Enregistrer cet espace" }));
    expect(transport.commands("ReviseProject")[1]?.request).toMatchObject({
      expected_revision: 3,
      payload: {
        sources: [
          {
            kind: "directory",
            path_or_uri: "/repos/concurrent",
            label: "concurrent",
            read_only: true,
          },
          { kind: "directory", path_or_uri: "/repos/nouveau", label: "nouveau", read_only: false },
        ],
      },
    });
  });

  it("présente directement les changements Git dans l’espace de travail", async () => {
    const transport = new FixtureTransport({ queries: { ListProjects: result([]) } });
    render(
      <WorkspacesSpace
        transport={transport}
        diff={{
          title: "README",
          path: "README.md",
          baseRevision: "base",
          targetRevision: "travail",
          totalLines: 2,
          originalText: `avant ${"colonne ".repeat(80)}\n`,
          modifiedText: `après ${"colonne ".repeat(80)}\n`,
        }}
      />,
    );
    expect(await screen.findByTestId("codemirror-diff-host")).toBeVisible();
    expect(screen.getByLabelText("Révision de base du diff")).toHaveTextContent("avant colonne");
    expect(screen.getByLabelText("Révision cible du diff")).toHaveTextContent("après colonne");
    expect(screen.getByLabelText("Révision cible du diff")).toHaveAttribute(
      "contenteditable",
      "false",
    );
  });

  it("propose des autorisations lisibles dès le premier compte sans lancer la connexion", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListConnectorAccounts: result({ items: [] }),
        GetSecretReferenceStatus: result({ items: [] }),
        ListAssignments: result({ items: [] }),
      },
    });
    render(<ConnectorsSpace transport={transport} projectId={PROJECT} />);
    await user.click(await screen.findByText("Ajouter un compte", { selector: "summary" }));
    await user.click(screen.getByText("Options d’authentification", { selector: "summary" }));
    await user.click(screen.getByRole("combobox", { name: "Ajouter une autorisation connue" }));
    await user.keyboard("{ArrowDown}");
    await user.click(await screen.findByRole("option", { name: "Lire les fichiers Drive" }));
    expect(screen.getByRole("list", { name: "Autorisations demandées" })).toHaveTextContent(
      "Lire les fichiers Drive",
    );
    expect(transport.commands("ConnectAccount")).toHaveLength(0);
  });

  it("demande une réconciliation après une issue inconnue au lieu d’émettre une seconde reconstruction", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([{ project_id: PROJECT, name: "Atlas" }]),
        SearchKnowledge: result({ coverage_status: "unavailable", items: [] }),
        BrowseResources: result({ items: [] }),
      },
      commands: {
        RebuildIndex: () => {
          throw new Error("Coupure après émission");
        },
      },
    });
    render(<KnowledgeSpace transport={transport} />);
    const button = await screen.findByRole("button", { name: "Construire l’index" });
    await user.click(button);
    expect(await screen.findByText("Issue inconnue — réconciliation requise")).toBeVisible();
    expect(button).toBeDisabled();
    expect(transport.commands("RebuildIndex")).toHaveLength(1);
  });

  it.each([false, true])(
    "ajoute un dossier en lecture seule=%s avec sa révision exacte et conserve le projet",
    async (readOnly) => {
      const user = userEvent.setup();
      const sources = [
        { kind: "directory", path_or_uri: "/repos/atlas", label: "Sources", read_only: true },
      ];
      const repositories = [
        { repo_id: "atlas", root_path: "/repos/atlas", default_branch: "refs/heads/main" },
      ];
      const settings = { model_policy: "forbidden", nested: { retained: true } };
      let added = false;
      const transport = new FixtureTransport({
        queries: {
          ListProjects: result([{ project_id: PROJECT, name: "Atlas", revision: 4 }]),
          GetProject: result({
            project_id: PROJECT,
            name: "Atlas",
            description: "Projet conservé",
            weight: 2,
            revision: 4,
            primary_root_path: "/repos/atlas",
            sources,
            repositories,
            settings_json: settings,
          }),
          GetWorkspace: result({
            workspace_id: "ws-second",
            project_id: PROJECT,
            root_path: "/repos/second",
            kind: "directory",
            status: "active",
          }),
          ListWorkspaces: () =>
            result({
              items: added
                ? [
                    {
                      workspace_id: "ws-second",
                      project_id: PROJECT,
                      root_path: "/repos/second",
                      kind: "directory",
                      status: "active",
                    },
                  ]
                : [],
            }),
        },
        commands: {
          ReviseProject: ({ command_id, aggregate_id }) => {
            added = true;
            return {
              ...completed(command_id, aggregate_id),
              result_ref: "workspace:ws-second",
              state: readOnly ? "completed" : "accepted",
            };
          },
        },
      });
      render(<WorkspacesSpace transport={transport} />);
      await user.click(await screen.findByRole("button", { name: "Ajouter un espace de travail" }));
      await user.type(
        await screen.findByRole("combobox", { name: "Chemin du dossier" }),
        "/repos/second",
      );
      await user.keyboard("{Escape}");
      if (readOnly) {
        await user.click(screen.getByRole("combobox", { name: "Accès de la nouvelle source" }));
        await user.keyboard("{ArrowDown}");
        await user.click(await screen.findByRole("option", { name: "Lecture seule" }));
      }
      await user.click(screen.getByRole("button", { name: "Enregistrer cet espace" }));
      await waitFor(() => {
        expect(transport.commands("ReviseProject")).toHaveLength(1);
      });
      expect(transport.commands("ReviseProject")[0]?.request).toMatchObject({
        project_id: PROJECT,
        aggregate_id: PROJECT,
        expected_revision: 4,
        payload: {
          name: "Atlas",
          description: "Projet conservé",
          weight: 2,
          primary_root_path: "/repos/atlas",
          repositories,
          settings_json: settings,
          sources: [
            ...sources,
            {
              kind: "directory",
              path_or_uri: "/repos/second",
              label: "second",
              read_only: readOnly,
            },
          ],
          adopt_workspace: { root_path: "/repos/second" },
        },
      });
      expect(await screen.findByText("second", { selector: "strong" })).toBeVisible();
      expect(await screen.findByText("Espace enregistré et sélectionné.")).toBeVisible();
      expect(screen.getByRole("button", { name: "Enregistrer cet espace" })).toBeDisabled();
    },
  );

  it("expose les autorisations réellement accordées et garde une portée inconnue explicite", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListConnectorAccounts: result({
          items: [
            {
              account_id: PROJECT,
              provider: "notion",
              status: "connected",
              revision: 1,
              consented_scopes: ["read:content", "provider:opaque"],
            },
          ],
        }),
        GetSecretReferenceStatus: result({ items: [] }),
        ListAssignments: result({ items: [] }),
      },
    });
    render(<ConnectorsSpace transport={transport} projectId={PROJECT} />);
    expect(await screen.findByText("Lire le contenu")).toBeVisible();
    expect(screen.getByText("Autorisation spécifique au fournisseur")).toBeVisible();
  });

  it.each([
    ["offline_access", "Connecté", "Maintenir la connexion"],
    ["write:content", "Connecté · écriture", "Modifier les documents"],
  ])("ne déduit pas un droit de lecture depuis le scope %s", async (scope, status, permission) => {
    const transport = new FixtureTransport({
      queries: {
        ListConnectorAccounts: result({
          items: [
            {
              account_id: PROJECT,
              provider: "google_drive",
              status: "connected",
              revision: 1,
              consented_scopes: [scope],
            },
          ],
        }),
        GetSecretReferenceStatus: result({ items: [] }),
        ListAssignments: result({ items: [] }),
      },
    });
    render(<ConnectorsSpace transport={transport} projectId={PROJECT} />);
    expect(await screen.findByText(status)).toBeVisible();
    expect(screen.queryByText("Connecté · lecture")).not.toBeInTheDocument();
    expect(screen.getByText(permission)).toBeVisible();
  });

  it("construit l’index indisponible depuis l’action primaire puis relit son état observé", async () => {
    let indexed = false;
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([{ project_id: PROJECT, name: "Atlas" }]),
        SearchKnowledge: () =>
          result(
            indexed
              ? {
                  coverage_status: "complete",
                  freshness_status: "fresh",
                  items: [
                    {
                      entry_id: "guide",
                      title: "Guide Atlas",
                      kind: "document",
                      freshness: "fresh",
                    },
                  ],
                }
              : { coverage_status: "unavailable", freshness_status: "unavailable", items: [] },
          ),
        BrowseResources: result({ items: [] }),
      },
      commands: {
        RebuildIndex: ({ command_id, aggregate_id }) => {
          indexed = true;
          return completed(command_id, aggregate_id);
        },
      },
    });
    render(<KnowledgeSpace transport={transport} />);
    const build = await screen.findByRole("button", { name: "Construire l’index" });
    expect(build).toHaveClass("control-button-primary");
    await user.click(build);
    expect(transport.commands("RebuildIndex")[0]?.request).toMatchObject({
      project_id: PROJECT,
      payload: { scope: "project", reason: "Reconstruction demandée depuis les connaissances" },
    });
    expect(await screen.findByText("Index à jour")).toBeVisible();
    expect(await screen.findByText("Guide Atlas")).toBeVisible();
    expect(screen.getByRole("button", { name: "Reconstruire l’index" })).toBeVisible();
  });

  it("conserve l’état indisponible si le daemon refuse la reconstruction", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: result([{ project_id: PROJECT, name: "Atlas" }]),
        SearchKnowledge: result({ coverage_status: "unavailable", items: [] }),
        BrowseResources: result({ items: [] }),
      },
      commands: {
        RebuildIndex: () => {
          throw Object.assign(new Error("Index refusé pour cette session"), {
            code: "CapabilityDenied",
          });
        },
      },
    });
    render(<KnowledgeSpace transport={transport} />);
    await user.click(await screen.findByRole("button", { name: "Construire l’index" }));
    await waitFor(() => {
      expect(screen.getByTestId("knowledge-index-feedback")).toHaveTextContent("CapabilityDenied");
    });
    expect(screen.getByText("Index indisponible")).toBeVisible();
    expect(screen.queryByText("Index à jour")).not.toBeInTheDocument();
  });
});
