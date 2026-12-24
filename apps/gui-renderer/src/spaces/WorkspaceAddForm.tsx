// SPDX-License-Identifier: Apache-2.0

import { useEffect, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import type { WorkspaceChoice } from "../ipc/projectContext";
import { useRuntimeContext } from "../ipc/runtimeContext";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { fileLabel } from "./catalogPresentation";
import {
  CommandFeedbackBox,
  QueryStateView,
  asRecord,
  readOptionalString,
  useSpaceCommand,
} from "./shared";

export function WorkspaceAddForm({
  transport,
  projectId,
  onChange,
  onSelected,
  onClose,
}: {
  transport: TransportAdapter;
  projectId: string;
  onChange: () => void;
  onSelected: (workspace: WorkspaceChoice) => void;
  onClose: () => void;
}) {
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const [path, setPath] = useState("");
  const [access, setAccess] = useState("read_write");
  const [attempt, setAttempt] = useState(0);
  const [selectionNotice, setSelectionNotice] = useState("");
  const formRef = useRef<HTMLElement>(null);
  const focused = useRef(false);
  const request = useMemo<GuiQueryInput>(
    () => ({ project_id: projectId, payload: {} }),
    [projectId],
  );
  const projectRead = useIpcRead(transport, "GetProject", request, asRecord, attempt);
  const project = projectRead.state === "ready" ? projectRead.data : null;
  const command = useSpaceCommand(transport, onChange);
  const completed =
    command.state.kind === "receipt" &&
    ["accepted", "completed"].includes(command.state.receipt.state);
  const blocked =
    command.state.kind === "outcome_unknown" ||
    command.state.kind === "retryable" ||
    command.state.kind === "stale_lineage";
  const busy = command.state.kind === "submitting";
  const sources: readonly unknown[] =
    project && Array.isArray(project.sources) ? project.sources : [];
  const suggestions = sources.flatMap((source) => {
    const record = asRecord(source);
    const root = readOptionalString(record, "path_or_uri");
    return root && record.kind === "directory" ? [{ value: root, label: root }] : [];
  });
  useEffect(() => {
    if (projectRead.state === "ready" && !focused.current) {
      formRef.current?.querySelector<HTMLInputElement>("input")?.focus();
      focused.current = true;
    }
  }, [projectRead.state]);

  async function register() {
    if (!project || project.project_id !== projectId || typeof project.revision !== "number")
      return;
    const root = path.trim();
    if (!root) return;
    const declared =
      project.primary_root_path === root ||
      sources.some((source) => {
        const item = asRecord(source);
        return item.path_or_uri === root && item.kind !== "uri";
      }) ||
      (Array.isArray(project.repositories) &&
        project.repositories.some((repo) => asRecord(repo).root_path === root));
    const receipt = await command.submitReceipt("ReviseProject", {
      projectId,
      aggregateId: projectId,
      expectedRevision: project.revision,
      payload: {
        name: project.name,
        description: project.description,
        weight: project.weight,
        primary_root_path: project.primary_root_path,
        sources: declared
          ? sources
          : [
              ...sources,
              {
                kind: "directory",
                path_or_uri: root,
                label: fileLabel(root),
                read_only: access === "read_only",
              },
            ],
        repositories: project.repositories,
        settings_json: project.settings_json,
        adopt_workspace: { root_path: root },
      },
    });
    if (!receipt || !["accepted", "completed"].includes(receipt.state)) return;
    try {
      const workspaceId = receipt.result_ref?.startsWith("workspace:")
        ? receipt.result_ref.slice("workspace:".length)
        : null;
      if (workspaceId) {
        const response = await transport.executeQuery("GetWorkspace", {
          project_id: projectId,
          payload: { workspace_id: workspaceId },
        });
        const item = asRecord(response.result);
        const rootPath = readOptionalString(item, "root_path");
        if (
          item.workspace_id !== workspaceId ||
          item.project_id !== projectId ||
          !rootPath ||
          item.status === "retired"
        )
          throw new Error("Espace relu incohérent");
        onSelected({
          id: workspaceId,
          projectId,
          rootPath,
          repoId: readOptionalString(item, "repo_id"),
          worktreeId: readOptionalString(item, "worktree_id"),
          status: readOptionalString(item, "status"),
        });
        setSelectionNotice("Espace enregistré et sélectionné.");
        return;
      }
      throw new Error("Le reçu ne référence aucun espace de travail.");
    } catch {
      setSelectionNotice(
        "Le projet est enregistré. La sélection de l’espace est indisponible, actualisez la liste.",
      );
    }
  }

  return (
    <section
      className="catalog-pane workspace-add-form"
      ref={formRef}
      aria-label="Ajouter un espace de travail"
    >
      <div className="catalog-row">
        <h3>Ajouter un espace de travail</h3>
        <Button className="control-button" onPress={onClose}>
          Fermer
        </Button>
      </div>
      <p className="catalog-caption">
        Choisissez un dossier existant accessible au service local. Son chemin et ses droits seront
        vérifiés avant l’enregistrement.
      </p>
      <QueryStateView
        reading={projectRead}
        emptyCheck={() => false}
        emptyLabel=""
        errorLabel="Impossible de lire la configuration du projet."
        loadingLabel="Lecture du projet…"
        onRetry={() => {
          setAttempt((value) => value + 1);
        }}
      >
        {() => (
          <>
            <SmartField
              label="Chemin du dossier"
              value={path}
              onValueChange={setPath}
              options={suggestions}
              allowCustomValue
              placeholder="/chemin/vers/le/dossier"
              disabled={busy || blocked || completed}
            />
            <SmartField
              label="Accès de la nouvelle source"
              value={access}
              onValueChange={setAccess}
              options={[
                { value: "read_only", label: "Lecture seule" },
                { value: "read_write", label: "Lecture et écriture" },
              ]}
              disabled={busy || blocked || completed}
            />
            <div className="space-actions">
              <Button
                className="control-button control-button-primary"
                isDisabled={
                  readOnlySession ||
                  busy ||
                  blocked ||
                  completed ||
                  !path.trim() ||
                  typeof project?.revision !== "number" ||
                  project.project_id !== projectId
                }
                onPress={() => {
                  if (readOnlySession) return;
                  void register();
                }}
              >
                {busy ? "Enregistrement…" : "Enregistrer cet espace"}
              </Button>
            </div>
          </>
        )}
      </QueryStateView>
      {command.state.kind === "refused" && command.state.code === "RevisionConflict" ? (
        <div className="space-actions">
          <p className="catalog-caption">
            Le projet a été modifié. Relisez sa configuration avant de réessayer.
          </p>
          <Button
            className="control-button"
            isDisabled={projectRead.state === "loading"}
            onPress={() => {
              setAttempt((value) => value + 1);
            }}
          >
            Relire la configuration du projet
          </Button>
        </div>
      ) : null}
      {selectionNotice ? <p role="status">{selectionNotice}</p> : null}
      <CommandFeedbackBox
        state={command.state}
        testId="workspace-add-feedback"
        onRetryPreserved={() => {
          void command.retryPreserved();
        }}
        onInspectReceipt={() => {
          void command.inspectReceipt();
        }}
      />
    </section>
  );
}
