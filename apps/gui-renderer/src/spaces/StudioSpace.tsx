// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  CommandFeedbackBox,
  DEFAULT_AGGREGATE_UUID,
  DEFAULT_PROJECT_UUID,
  ParityOperationDrawer,
  QueryStateView,
  decodeRecordList,
  readNumber,
  readString,
  useSpaceCommand,
} from "./shared";

type RegistryEntry = {
  readonly id: string;
  readonly version: number;
  readonly namespace: string;
  readonly status: string;
};

function decodeSkills(value: unknown): RegistryEntry[] {
  return decodeRecordList(value, ["skills", "items"]).map((rec, idx) => ({
    id: readString(rec, "skill_id", readString(rec, "id", `skill-${String(idx)}`)),
    version: readNumber(rec, "version", 1),
    namespace: readString(rec, "namespace", "global"),
    status: readString(rec, "status", "draft"),
  }));
}

function decodeRoles(value: unknown): RegistryEntry[] {
  return decodeRecordList(value, ["roles", "items"]).map((rec, idx) => ({
    id: readString(rec, "role_id", readString(rec, "id", `role-${String(idx)}`)),
    version: readNumber(rec, "version", 1),
    namespace: readString(rec, "namespace", "project"),
    status: readString(rec, "status", "draft"),
  }));
}

export function StudioSpace({
  transport,
  projectId = DEFAULT_PROJECT_UUID,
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

  const searchReq = useMemo<GuiQueryInput>(
    () => ({ project_id: projectId, payload: { query: searchTerm } }),
    [projectId, searchTerm],
  );
  const skillsRead = useIpcRead(transport, "SearchSkills", searchReq, decodeSkills, attempt);
  const rolesRead = useIpcRead(transport, "SearchRoles", searchReq, decodeRoles, attempt);

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, refresh);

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
            {(skills) => (
              <ul className="space-list">
                {skills.map((skill) => (
                  <li key={`${skill.id}-${String(skill.version)}`} className="space-list-row">
                    <div>
                      <strong className="mono">
                        {skill.id}@{String(skill.version)}
                      </strong>
                      <span className="badge" style={{ marginLeft: "6px" }}>
                        {skill.namespace}
                      </span>
                    </div>
                    <span className="badge badge-success">{skill.status}</span>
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
                    <div>
                      <strong className="mono">
                        {role.id}@{String(role.version)}
                      </strong>
                      <span className="badge" style={{ marginLeft: "6px" }}>
                        {role.namespace}
                      </span>
                    </div>
                    <span className="badge">{role.status}</span>
                  </li>
                ))}
              </ul>
            )}
          </QueryStateView>
        </section>
      </div>

      <div className="space-form-stack" style={{ marginTop: "12px" }}>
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

      <div className="space-actions" style={{ marginTop: "8px" }}>
        <Button
          className="control-button control-button-primary"
          onPress={() => {
            void cmd.submit("CreateSkillDraft", {
              projectId,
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
          onPress={() => {
            void cmd.submit("SaveSkillDraft", {
              projectId,
              aggregateId: draftId,
              expectedRevision: 1,
              payload: { skill_id: skillName, content: skillContent },
            });
          }}
        >
          Sauvegarder brouillon skill
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("ValidateSkill", {
              projectId,
              aggregateId: draftId,
              expectedRevision: 1,
              payload: {},
            });
          }}
        >
          Valider contrat skill
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("PublishSkillVersion", {
              projectId,
              aggregateId: draftId,
              expectedRevision: 1,
              payload: {},
            });
          }}
        >
          Publier skill
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("DeprecateSkillVersion", {
              projectId,
              aggregateId: DEFAULT_AGGREGATE_UUID,
              expectedRevision: 1,
              payload: { reason: "Remplacé par nouvelle version" },
            });
          }}
        >
          Déprécier skill
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("RevokeSkillVersion", {
              projectId,
              aggregateId: DEFAULT_AGGREGATE_UUID,
              expectedRevision: 1,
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
              projectId,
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

      <ParityOperationDrawer spaceId="skills" transport={transport} projectId={projectId} />
    </section>
  );
}
