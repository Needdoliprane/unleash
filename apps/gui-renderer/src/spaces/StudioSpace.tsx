// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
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

function decodeSkills(value: unknown): RegistryEntry[] {
  return decodeRecordList(value, ["skills", "items"]).map((rec, idx) => {
    const id = readString(rec, "skill_id", readString(rec, "id", `skill-${String(idx)}`));
    const agg = readOptionalString(rec, "draft_id") ?? readOptionalString(rec, "version_id");
    return {
      id,
      aggregateId: agg && isValidUuid(agg) ? agg : isValidUuid(id) ? id : null,
      version: readNumber(rec, "version", 1),
      revision: readNumber(rec, "revision", 1),
      namespace: readString(rec, "namespace", "global"),
      status: readString(rec, "status", "draft"),
    };
  });
}

function decodeRoles(value: unknown): RegistryEntry[] {
  return decodeRecordList(value, ["roles", "items"]).map((rec, idx) => {
    const id = readString(rec, "role_id", readString(rec, "id", `role-${String(idx)}`));
    const agg = readOptionalString(rec, "draft_id") ?? readOptionalString(rec, "version_id");
    return {
      id,
      aggregateId: agg && isValidUuid(agg) ? agg : isValidUuid(id) ? id : null,
      version: readNumber(rec, "version", 1),
      revision: readNumber(rec, "revision", 1),
      namespace: readString(rec, "namespace", "project"),
      status: readString(rec, "status", "draft"),
    };
  });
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
  const [searchTerm, setSearchTerm] = useState("");
  const [skillName, setSkillName] = useState("skill.reconcile");
  const [skillContent, setSkillContent] = useState("# SKILL\n## Contrat\nSortie typée JSON.");
  const [draftId] = useState(() => newUuid());
  const [draftRevision, setDraftRevision] = useState(0);
  const [selectedSkillId, setSelectedSkillId] = useState<string | null>(null);

  const projectsDir = useProjectDirectory(
    transport,
    projectId,
    attempt,
    projectId === undefined,
  );
  const activeProject = projectId ?? projectsDir.selectedProjectId;

  const searchReq = useMemo<GuiQueryInput>(
    () => ({ project_id: activeProject, payload: { query: searchTerm } }),
    [activeProject, searchTerm],
  );
  const skillsRead = useIpcRead(transport, "SearchSkills", searchReq, decodeSkills, attempt);
  const rolesRead = useIpcRead(transport, "SearchRoles", searchReq, decodeRoles, attempt);

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, (op, receipt) => {
    if (op === "CreateSkillDraft" || op === "SaveSkillDraft") {
      setDraftRevision(receipt.new_revision > 0 ? receipt.new_revision : 1);
    }
    refresh();
  });

  const skills = useMemo(() => (skillsRead.state === "ready" ? skillsRead.data : []), [skillsRead]);
  const selectedSkill = useMemo(() => {
    if (selectedSkillId) {
      const match = skills.find((s) => s.id === selectedSkillId);
      if (match) {
        return match;
      }
    }
    return skills[0] ?? null;
  }, [selectedSkillId, skills]);

  const lifecycleTargetId = selectedSkill?.aggregateId ?? null;

  return (
    <section className="panel-card space-panel" aria-labelledby={headingId}>
      <div className="panel-header">
        <div>
          <h2 id={headingId} className="panel-title">
            Studio — Registre versionné Skills, Rôles &amp; Contrats
          </h2>
          <p className="space-subtitle">
            Découverte préalable, brouillon sous révision, validation des contrats, publication,
            dépréciation et révocation.
          </p>
        </div>
        <div className="header-meta">
          <input
            aria-label="Rechercher skills et rôles"
            className="control-input"
            placeholder="Filtrer par nom ou namespace…"
            value={searchTerm}
            onChange={(e) => {
              setSearchTerm(e.currentTarget.value);
            }}
          />
          <Button className="control-button" onPress={refresh}>
            Actualiser registre
          </Button>
        </div>
      </div>

      <div className="space-grid">
        <section className="space-subcard" aria-label="Catalogue des Skills">
          <h3>Skills versionnés</h3>
          <QueryStateView
            reading={skillsRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucun skill enregistré dans cette portée."
            onRetry={refresh}
          >
            {(items) => (
              <ul className="space-list">
                {items.map((skill) => (
                  <li
                    key={`${skill.id}-${String(skill.version)}`}
                    className="space-list-row"
                    data-selected={selectedSkill?.id === skill.id}
                  >
                    <div className="space-inline-badge">
                      <strong className="mono">
                        {skill.id}@{String(skill.version)}
                      </strong>
                      <span className="badge">{skill.namespace}</span>
                    </div>
                    <div className="header-meta">
                      <span className="badge badge-success">{skill.status}</span>
                      <Button
                        className="control-button"
                        aria-pressed={selectedSkill?.id === skill.id}
                        onPress={() => {
                          setSelectedSkillId(skill.id);
                        }}
                      >
                        Sélectionner
                      </Button>
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>
        </section>

        <section className="space-subcard" aria-label="Catalogue des Rôles">
          <h3>Rôles &amp; Contrats associés</h3>
          <QueryStateView
            reading={rolesRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucun rôle enregistré dans cette portée."
            onRetry={refresh}
          >
            {(roles) => (
              <ul className="space-list">
                {roles.map((role) => (
                  <li key={`${role.id}-${String(role.version)}`} className="space-list-row">
                    <div className="space-inline-badge">
                      <strong className="mono">
                        {role.id}@{String(role.version)}
                      </strong>
                      <span className="badge">{role.namespace}</span>
                    </div>
                    <span className="badge">{role.status}</span>
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>
        </section>
      </div>

      <div className="space-form-stack">
        <label className="space-field">
          <span>Identifiant du brouillon Skill</span>
          <input
            className="control-input mono"
            value={skillName}
            onChange={(e) => {
              setSkillName(e.currentTarget.value);
            }}
          />
        </label>
        <label className="space-field">
          <span>Contenu intégral SKILL &amp; Contrat</span>
          <textarea
            className="control-input mono"
            rows={4}
            value={skillContent}
            onChange={(e) => {
              setSkillContent(e.currentTarget.value);
            }}
          />
        </label>
      </div>

      <div className="space-actions space-mt-2">
        <Button
          className="control-button control-button-primary"
          onPress={() => {
            void cmd.submit("CreateSkillDraft", {
              projectId: activeProject,
              aggregateId: draftId,
              expectedRevision: 0,
              payload: { skill_id: skillName, content: skillContent },
            });
          }}
        >
          Créer brouillon skill
        </Button>
        <Button
          className="control-button"
          isDisabled={draftRevision < 1}
          onPress={() => {
            void cmd.submit("SaveSkillDraft", {
              projectId: activeProject,
              aggregateId: draftId,
              expectedRevision: draftRevision,
              payload: { skill_id: skillName, content: skillContent },
            });
          }}
        >
          Sauvegarder brouillon skill
        </Button>
        <Button
          className="control-button"
          isDisabled={draftRevision < 1}
          onPress={() => {
            void cmd.submit("ValidateSkill", {
              projectId: activeProject,
              aggregateId: draftId,
              expectedRevision: draftRevision,
              payload: {},
            });
          }}
        >
          Valider contrat skill
        </Button>
        <Button
          className="control-button"
          isDisabled={draftRevision < 1}
          onPress={() => {
            void cmd.submit("PublishSkillVersion", {
              projectId: activeProject,
              aggregateId: draftId,
              expectedRevision: draftRevision,
              payload: {},
            });
          }}
        >
          Publier skill
        </Button>
        <Button
          className="control-button"
          isDisabled={!lifecycleTargetId || !selectedSkill}
          onPress={() => {
            if (!lifecycleTargetId || !selectedSkill) {
              return;
            }
            void cmd.submit("DeprecateSkillVersion", {
              projectId: activeProject,
              aggregateId: lifecycleTargetId,
              expectedRevision: selectedSkill.revision,
              payload: { reason: "Remplacé par nouvelle version" },
            });
          }}
        >
          Déprécier skill
        </Button>
        <Button
          className="control-button"
          isDisabled={!lifecycleTargetId || !selectedSkill}
          onPress={() => {
            if (!lifecycleTargetId || !selectedSkill) {
              return;
            }
            void cmd.submit("RevokeSkillVersion", {
              projectId: activeProject,
              aggregateId: lifecycleTargetId,
              expectedRevision: selectedSkill.revision,
              payload: { reason: "Révocation contrat" },
            });
          }}
        >
          Révoquer skill
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("CreateRoleDraft", {
              projectId: activeProject,
              aggregateId: newUuid(),
              expectedRevision: 0,
              payload: { role_id: "role.verifier", skills: [skillName] },
            });
          }}
        >
          Créer brouillon rôle
        </Button>
      </div>

      <CommandFeedbackBox
        state={cmd.state}
        testId="studio-command-feedback"
        onRetryPreserved={() => {
          void cmd.retryPreserved();
        }}
        onInspectReceipt={() => {
          void cmd.inspectReceipt();
        }}
      />

      <ParityOperationDrawer
        spaceId="skills"
        transport={transport}
        projectId={activeProject}
        defaultAggregateId={lifecycleTargetId ?? draftId}
      />
    </section>
  );
}
