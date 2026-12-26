// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import { useRuntimeContext } from "../ipc/runtimeContext";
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
  readonly scopeKind: string;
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
    const namespace = readString(record, "namespace", "global");
    const scopeKind = readString(
      record,
      "scope_kind",
      namespace === "global" ? "global" : "project",
    );
    return {
      id,
      aggregateId: isValidUuid(aggregateId) ? aggregateId : null,
      version: readNumber(record, "version", 1),
      revision: readNumber(record, "revision", 1),
      scopeKind,
      namespace,
      status: readString(record, "status", "draft"),
    };
  });
}

const decodeSkills = (value: unknown) => decodeRegistry(value, "skill");
const decodeRoles = (value: unknown) => decodeRegistry(value, "role");
const publicationLabels: Readonly<Record<string, string>> = {
  draft: "Brouillon",
  validated: "Brouillon validé",
  published: "Publié",
  deprecated: "Déprécié",
  revoked: "Révoqué",
};
const roleSuggestions = [
  { value: "role.verifier", label: "Vérificateur" },
  { value: "role.documenter", label: "Documentaliste" },
];
const roleLevelOptions = [
  { value: "N", label: "N · Exécution" },
  { value: "N+1", label: "N+1 · Pilotage" },
  { value: "N+2", label: "N+2 · Stratégie" },
];

function buildCanonicalRoleDocument(
  roleId: string,
  level: string,
  skillId: string,
  projectId: string | null,
  selected?: RegistryEntry,
): string {
  const scope = projectId
    ? { kind: "project", owner_id: projectId }
    : { kind: "global", owner_id: "global" };
  const entrySkill = {
    id: skillId || "skill.default",
    version: selected?.version ?? 1,
    scope: selected
      ? {
          kind: selected.scopeKind,
          owner_id: selected.scopeKind === "global" ? null : selected.namespace,
        }
      : scope,
  };
  return JSON.stringify({
    schema_version: "unleash.role.v1",
    role_id: roleId,
    version: 1,
    scope,
    level,
    entry_skill: entrySkill,
    skills: [entrySkill],
    contracts: [{ id: "contract.default", version: 1, scope }],
    requested_capabilities: [],
  });
}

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
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [search, setSearch] = useState("");
  const [draftId] = useState(() => newUuid());
  const [selectedVersion, setSelectedVersion] = useState<string | null>(null);
  const [roleName, setRoleName] = useState("role.verifier");
  const [roleLevel, setRoleLevel] = useState("N");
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
                            isDisabled={readOnlySession || busy}
                            onPress={() => {
                              if (readOnlySession || !entry.aggregateId) return;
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
                            isDisabled={readOnlySession || busy}
                            onPress={() => {
                              if (readOnlySession || !entry.aggregateId) return;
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
            readOnlySession={readOnlySession}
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
              label="Niveau hiérarchique"
              options={roleLevelOptions}
              value={roleLevel}
              onValueChange={(next) => {
                if (next === "N" || next === "N+1" || next === "N+2") {
                  setRoleLevel(next);
                }
              }}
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
                isDisabled={readOnlySession || busy || !roleName.trim()}
                onPress={() => {
                  if (readOnlySession) return;
                  const trimmedRole = roleName.trim();
                  const matchedSkill = skills.find(
                    (entry) =>
                      entry.id === roleSkill && entry.status === "published" && entry.version > 0,
                  );
                  const skillDepRef = matchedSkill
                    ? `skill:${matchedSkill.scopeKind}:${matchedSkill.namespace}:${matchedSkill.id}@${String(matchedSkill.version)}`
                    : roleSkill;
                  void command.submit("CreateRoleDraft", {
                    projectId: activeProject,
                    payload: {
                      role_id: trimmedRole,
                      scope_kind: activeProject ? "project" : "global",
                      skills: skillDepRef ? [skillDepRef] : [],
                      content: buildCanonicalRoleDocument(
                        trimmedRole,
                        roleLevel,
                        roleSkill,
                        activeProject,
                        matchedSkill,
                      ),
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
