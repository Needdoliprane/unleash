// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import { SkillDraftEditor } from "./SkillDraftEditor";
import { RegistryPreview } from "./RegistryPreview";
import "./explorationV2.css";
import { CatalogDetails, CatalogHeader, CatalogMeta, CatalogStatus } from "./catalogPresentation";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  decodeRecordList,
  isValidUuid,
  readNumber,
  readOptionalString,
  readString,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";

type RegistryEntry = {
  readonly id: string;
  readonly aggregateId: string | null;
  readonly version: number;
  readonly revision: number;
  readonly namespace: string;
  readonly status: string;
};

function decodeRegistry(value: unknown, kind: "skill" | "role"): RegistryEntry[] {
  return decodeRecordList(value, [`${kind}s`, "items"]).map((record, index) => {
    const id = readString(
      record,
      `${kind}_id`,
      readString(record, "id", `${kind}-${String(index)}`),
    );
    const aggregateId =
      readOptionalString(record, "draft_id") ?? readOptionalString(record, "version_id") ?? id;
    return {
      id,
      aggregateId: isValidUuid(aggregateId) ? aggregateId : null,
      version: readNumber(record, "version", 1),
      revision: readNumber(record, "revision", 1),
      namespace: readString(record, "namespace", "global"),
      status: readString(record, "status", "draft"),
    };
  });
}

const decodeSkills = (value: unknown) => decodeRegistry(value, "skill");
const decodeRoles = (value: unknown) => decodeRegistry(value, "role");
const publicationLabels: Readonly<Record<string, string>> = {
  draft: "Brouillon",
  validated: "Vérification disponible",
  published: "Publié",
  deprecated: "Déprécié",
  revoked: "Révoqué",
};
const roleSuggestions = [
  { value: "role.verifier", label: "Vérificateur" },
  { value: "role.documenter", label: "Documentaliste" },
];

function scopeLabel(namespace: string, projectId: string | null, projectName: string | null) {
  if (namespace === "global") return "Tous les projets";
  if (namespace === projectId || namespace === "project") return projectName ?? "Projet actif";
  return "Portée dédiée";
}

function entryKey(entry: RegistryEntry): string {
  return entry.aggregateId ?? `${entry.namespace}:${entry.id}@${String(entry.version)}`;
}

export function StudioSpace({
  transport,
  projectId,
}: {
  transport: TransportAdapter;
  projectId?: string | null;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [search, setSearch] = useState("");
  const [draftId] = useState(() => newUuid());
  const [selectedVersion, setSelectedVersion] = useState<string | null>(null);
  const [roleName, setRoleName] = useState("role.verifier");
  const [roleSkill, setRoleSkill] = useState("");
  const [preview, setPreview] = useState<{ kind: "skill" | "role"; key: string } | null>(null);

  const projectsDir = useProjectDirectory(transport, projectId, attempt, projectId === undefined);
  const activeProject = projectId ?? projectsDir.selectedProjectId;
  const projectName = projectsDir.selectedProject?.name ?? null;
  const req = useMemo<GuiQueryInput>(
    () => ({ project_id: activeProject, payload: { query: search.trim() } }),
    [activeProject, search],
  );
  const skillsRead = useIpcRead(transport, "SearchSkills", req, decodeSkills, attempt);
  const rolesRead = useIpcRead(transport, "SearchRoles", req, decodeRoles, attempt);
  const refresh = useCallback(() => {
    setAttempt((number) => number + 1);
  }, []);
  const command = useSpaceCommand(transport, refresh);
  const busy = command.state.kind === "submitting";
  const skills = skillsRead.state === "ready" ? skillsRead.data : (skillsRead.previousData ?? []);
  const roles = rolesRead.state === "ready" ? rolesRead.data : (rolesRead.previousData ?? []);
  const names = [...new Set([...skills, ...roles].map((entry) => entry.id))].map((name) => ({
    value: name,
    label: name,
  }));
  const skillOptions = [
    ...new Set([...skills.map((entry) => entry.id), ...(roleSkill ? [roleSkill] : [])]),
  ].map((name) => ({
    value: name,
    label: name,
  }));
  const target = skills.find(
    (entry) => entry.aggregateId === selectedVersion && selectedVersion !== null,
  );

  return (
    <section className="catalog-page exploration-page studio-page" aria-labelledby={headingId}>
      <CatalogHeader
        id={headingId}
        title="Atelier Compétences"
        description="Préparez les consignes que vos agents pourront réutiliser."
        actions={
          <Button className="control-button" onPress={refresh}>
            Actualiser le registre
          </Button>
        }
      />
      <section className="catalog-pane" aria-label="Recherche dans le registre">
        <SmartField
          label="Rechercher une compétence ou un rôle"
          value={search}
          onValueChange={setSearch}
          options={names}
          allowCustomValue
          clearable
        />
      </section>
      <div className="catalog-layout">
        <section className="catalog-pane" aria-label="Catalogue des compétences">
          <h3>Compétences</h3>
          <QueryStateView
            reading={skillsRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel={
              search ? "Aucune compétence correspondante." : "Aucune compétence dans cette portée."
            }
            loadingLabel="Chargement des compétences…"
            errorLabel="Impossible de charger les compétences."
            onRetry={refresh}
          >
            {(items) => (
              <ul className="exploration-cards">
                {items.map((entry) => (
                  <li key={entryKey(entry)} className="exploration-card">
                    <div className="catalog-row">
                      <div className="catalog-row-name">
                        <strong>{entry.id}</strong>
                        <span className="catalog-caption">
                          {entry.version > 0 ? `Version ${String(entry.version)} · ` : ""}
                          {scopeLabel(entry.namespace, activeProject, projectName)}
                        </span>
                      </div>
                      <CatalogStatus
                        label={publicationLabels[entry.status] ?? entry.status}
                        tone={
                          entry.status === "published"
                            ? "success"
                            : entry.status === "revoked"
                              ? "danger"
                              : "neutral"
                        }
                      />
                    </div>
                    {entry.aggregateId ? (
                      <>
                        <Button
                          className="control-button"
                          aria-expanded={
                            preview?.kind === "skill" && preview.key === entryKey(entry)
                          }
                          onPress={() => {
                            setPreview(
                              preview?.kind === "skill" && preview.key === entryKey(entry)
                                ? null
                                : { kind: "skill", key: entryKey(entry) },
                            );
                          }}
                        >
                          Voir les consignes et le contrat
                        </Button>
                        {preview?.kind === "skill" && preview.key === entryKey(entry) ? (
                          <RegistryPreview
                            key={`${activeProject ?? "global"}:${entryKey(entry)}`}
                            transport={transport}
                            projectId={activeProject}
                            kind="skill"
                            aggregateId={entry.aggregateId}
                            draft={entry.status === "draft" || entry.status === "validated"}
                          />
                        ) : null}
                      </>
                    ) : null}
                    {entry.version > 0 && entry.aggregateId ? (
                      <CatalogDetails
                        title={`Gérer ${entry.id} · version ${String(entry.version)}`}
                      >
                        <div className="space-actions">
                          <Button
                            className="control-button"
                            isDisabled={busy}
                            onPress={() => {
                              if (!entry.aggregateId) return;
                              setSelectedVersion(entry.aggregateId);
                              void command.submit("DeprecateSkillVersion", {
                                projectId: activeProject,
                                aggregateId: entry.aggregateId,
                                expectedRevision: entry.revision,
                                payload: { reason: "Dépréciation demandée depuis l’atelier" },
                              });
                            }}
                          >
                            Déprécier la version
                          </Button>
                          <Button
                            className="control-button"
                            isDisabled={busy}
                            onPress={() => {
                              if (!entry.aggregateId) return;
                              setSelectedVersion(entry.aggregateId);
                              void command.submit("RevokeSkillVersion", {
                                projectId: activeProject,
                                aggregateId: entry.aggregateId,
                                expectedRevision: entry.revision,
                                payload: { reason: "Révocation demandée depuis l’atelier" },
                              });
                            }}
                          >
                            Révoquer la version
                          </Button>
                        </div>
                      </CatalogDetails>
                    ) : null}
                    <CatalogDetails title="Détails techniques">
                      <CatalogMeta
                        rows={[
                          ["Référence", entry.aggregateId],
                          ["Espace de noms", entry.namespace],
                          ["Révision", entry.revision],
                          ["État", entry.status],
                        ]}
                      />
                    </CatalogDetails>
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>
          <SkillDraftEditor
            key={activeProject ?? "global"}
            draftId={draftId}
            transport={transport}
            projectId={activeProject}
            onChange={refresh}
          />
        </section>

        <section className="catalog-pane" aria-label="Catalogue des rôles">
          <h3>Rôles</h3>
          <QueryStateView
            reading={rolesRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucun rôle dans cette portée."
            loadingLabel="Chargement des rôles…"
            errorLabel="Impossible de charger les rôles."
            onRetry={refresh}
          >
            {(items) => (
              <ul className="exploration-cards">
                {items.map((entry) => (
                  <li key={entryKey(entry)} className="exploration-card">
                    <div className="catalog-row">
                      <div className="catalog-row-name">
                        <strong>{entry.id}</strong>
                        <span className="catalog-caption">
                          {entry.version > 0 ? `Version ${String(entry.version)} · ` : ""}
                          {scopeLabel(entry.namespace, activeProject, projectName)}
                        </span>
                      </div>
                      <CatalogStatus
                        label={publicationLabels[entry.status] ?? entry.status}
                        tone={entry.status === "published" ? "success" : "neutral"}
                      />
                    </div>
                    {entry.aggregateId ? (
                      <>
                        <Button
                          className="control-button"
                          aria-expanded={
                            preview?.kind === "role" && preview.key === entryKey(entry)
                          }
                          onPress={() => {
                            setPreview(
                              preview?.kind === "role" && preview.key === entryKey(entry)
                                ? null
                                : { kind: "role", key: entryKey(entry) },
                            );
                          }}
                        >
                          Voir le rôle et ses autorisations
                        </Button>
                        {preview?.kind === "role" && preview.key === entryKey(entry) ? (
                          <RegistryPreview
                            key={`${activeProject ?? "global"}:${entryKey(entry)}`}
                            transport={transport}
                            projectId={activeProject}
                            kind="role"
                            aggregateId={entry.aggregateId}
                            draft={entry.status === "draft" || entry.status === "validated"}
                          />
                        ) : null}
                      </>
                    ) : null}
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>
          <CatalogDetails title="Nouveau rôle">
            <SmartField
              label="Nom du rôle"
              options={roleSuggestions}
              value={roleName}
              onValueChange={setRoleName}
              allowCustomValue
            />
            <SmartField
              label="Compétence associée"
              options={skillOptions}
              value={roleSkill}
              onValueChange={setRoleSkill}
              clearable
            />
            <div className="space-actions">
              <Button
                className="control-button"
                isDisabled={busy || !roleName.trim()}
                onPress={() => {
                  void command.submit("CreateRoleDraft", {
                    projectId: activeProject,
                    payload: {
                      role_id: roleName.trim(),
                      skills: roleSkill ? [roleSkill] : [],
                    },
                  });
                }}
              >
                Créer le brouillon de rôle
              </Button>
            </div>
          </CatalogDetails>
        </section>
      </div>
      <CommandFeedbackBox
        state={command.state}
        testId="studio-command-feedback"
        onRetryPreserved={() => {
          void command.retryPreserved();
        }}
        onInspectReceipt={() => {
          void command.inspectReceipt();
        }}
      />
      <ParityOperationDrawer
        spaceId="skills"
        transport={transport}
        projectId={activeProject}
        defaultAggregateId={target?.aggregateId ?? draftId}
      />
    </section>
  );
}
