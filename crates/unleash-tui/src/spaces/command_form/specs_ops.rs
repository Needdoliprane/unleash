// SPDX-License-Identifier: Apache-2.0
//! Spécifications de formulaires pour skills, rôles, connaissances, rapports,
//! terminaux, connecteurs, fournisseurs, sécurité, actions, gouvernance et sauvegardes.

use serde_json::Value;
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::OperationName;
use uuid::Uuid;

use crate::spaces::settings::{
    ALL_PROVIDER_KINDS, canonical_connector_auth_mode, canonical_connector_client_profile,
    provider_profile_preset,
};
use crate::state::TuiState;

use super::CommandSpec;
use super::fields::{
    bool_f, csv_f, ctx_lineage, ctx_project_rev, enum_f, int_f, opt_mission, opt_project,
    opt_uuid_str, sha_f, txt, uuid_f,
};

pub(super) fn spec_skill_drafts(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let studio_entry = state
        .spaces
        .studio
        .entries
        .get(state.spaces.studio.selected);
    let entry_id = studio_entry.map_or("skill.example", |e| e.id.as_str());
    let entry_rev = studio_entry.map_or(Revision::new(1), |e| e.revision);
    let entry_uuid = studio_entry.and_then(|e| e.id.parse::<Uuid>().ok());
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::CreateSkillDraft => CommandSpec {
            summary: "Créer un brouillon de Skill dans le Studio",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "skill_id",
                    "ID Skill",
                    entry_id,
                    true,
                    "Identifiant logique",
                ),
                txt(
                    "content",
                    "Contenu",
                    "name: skill\nversion: 1\n",
                    true,
                    "Définition du skill",
                ),
            ],
        },
        OperationName::SaveSkillDraft => CommandSpec {
            summary: "Sauvegarder le brouillon du Skill sélectionné",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or(fresh),
            expected_revision: entry_rev,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "skill_id",
                    "ID Skill",
                    entry_id,
                    false,
                    "Identifiant logique",
                ),
                txt(
                    "content",
                    "Contenu",
                    studio_entry.map_or("name: skill\n", |e| e.draft_content.as_str()),
                    true,
                    "Contenu",
                ),
                txt("reason", "Motif", "Édition Studio TUI", false, "Motif"),
            ],
        },
        OperationName::ValidateSkill => CommandSpec {
            summary: "Valider les contrats du Skill sélectionné",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or(fresh),
            expected_revision: entry_rev,
            requires_confirmation: false,
            fields: vec![txt(
                "artifact_id",
                "ID Skill",
                entry_id,
                true,
                "Identifiant skill",
            )],
        },
        _ => return None,
    })
}

pub(super) fn spec_skill_eval_pub(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let studio_entry = state
        .spaces
        .studio
        .entries
        .get(state.spaces.studio.selected);
    let entry_id = studio_entry.map_or("skill.example", |e| e.id.as_str());
    let entry_rev = studio_entry.map_or(Revision::new(1), |e| e.revision);
    let entry_uuid = studio_entry.and_then(|e| e.id.parse::<Uuid>().ok());
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::RequestSkillEvaluation => CommandSpec {
            summary: "Demander une évaluation reproductible de Skill sur corpus",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or_else(Uuid::nil),
            expected_revision: entry_rev,
            requires_confirmation: false,
            fields: vec![
                uuid_f(
                    "draft_id",
                    "ID brouillon Skill",
                    &opt_uuid_str(entry_uuid),
                    false,
                    "UUID du brouillon (ou laisser vide pour registry_version_id)",
                ),
                uuid_f(
                    "registry_version_id",
                    "ID version registre",
                    "",
                    false,
                    "UUID version publiée optionnel",
                ),
                sha_f(
                    "content_digest",
                    "Digest contenu",
                    studio_entry
                        .and_then(|e| e.content_digest.as_deref())
                        .unwrap_or(""),
                    true,
                    "sha256:...",
                ),
                txt(
                    "corpus_ref",
                    "Référence corpus",
                    "corpus.default",
                    true,
                    "Corpus d'évaluation",
                ),
                enum_f(
                    "mode",
                    "Mode",
                    "replay",
                    &["replay", "supervised"],
                    "Mode autorisé",
                ),
            ],
        },
        OperationName::PublishSkillVersion
        | OperationName::DeprecateSkillVersion
        | OperationName::RevokeSkillVersion => CommandSpec {
            summary: "Gérer le cycle de vie publié du Skill sélectionné",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or(fresh),
            expected_revision: entry_rev,
            requires_confirmation: true,
            fields: vec![
                txt(
                    "artifact_id",
                    "ID Skill",
                    entry_id,
                    true,
                    "Identifiant skill",
                ),
                txt(
                    "version",
                    "Version",
                    studio_entry.map_or("1", |e| e.version.as_str()),
                    false,
                    "Version",
                ),
                txt("reason", "Motif", "Décision registre TUI", false, "Motif"),
            ],
        },
        _ => return None,
    })
}

pub(super) fn spec_role_drafts(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let studio_entry = state
        .spaces
        .studio
        .entries
        .get(state.spaces.studio.selected);
    let entry_id = studio_entry.map_or("role.reviewer", |e| e.id.as_str());
    let entry_rev = studio_entry.map_or(Revision::new(1), |e| e.revision);
    let entry_uuid = studio_entry.and_then(|e| e.id.parse::<Uuid>().ok());
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::CreateRoleDraft => CommandSpec {
            summary: "Créer un brouillon de Rôle composé de Skills",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "role_id",
                    "ID Rôle",
                    "role.reviewer",
                    true,
                    "Identifiant logique",
                ),
                csv_f(
                    "skills",
                    "Skills liés",
                    "skill.review",
                    false,
                    "Séparés par virgules",
                ),
                txt(
                    "content",
                    "Contenu",
                    "role: reviewer\n",
                    false,
                    "Définition du rôle",
                ),
            ],
        },
        OperationName::SaveRoleDraft => CommandSpec {
            summary: "Sauvegarder le brouillon du Rôle sélectionné",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or(fresh),
            expected_revision: entry_rev,
            requires_confirmation: false,
            fields: vec![
                txt("role_id", "ID Rôle", entry_id, false, "Identifiant logique"),
                csv_f("skills", "Skills", "skill.review", false, "Skills liés"),
                txt("content", "Contenu", "role: reviewer\n", false, "Contenu"),
            ],
        },
        _ => return None,
    })
}

pub(super) fn spec_role_versions(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let studio_entry = state
        .spaces
        .studio
        .entries
        .get(state.spaces.studio.selected);
    let entry_id = studio_entry.map_or("role.reviewer", |e| e.id.as_str());
    let entry_rev = studio_entry.map_or(Revision::new(1), |e| e.revision);
    let entry_uuid = studio_entry.and_then(|e| e.id.parse::<Uuid>().ok());
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::ValidateRole => CommandSpec {
            summary: "Valider les contrats du Rôle sélectionné",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or(fresh),
            expected_revision: entry_rev,
            requires_confirmation: false,
            fields: vec![txt(
                "artifact_id",
                "ID Rôle",
                entry_id,
                true,
                "Identifiant rôle",
            )],
        },
        OperationName::PublishRoleVersion
        | OperationName::DeprecateRoleVersion
        | OperationName::RevokeRoleVersion => CommandSpec {
            summary: "Gérer le cycle de vie publié du Rôle sélectionné",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or(fresh),
            expected_revision: entry_rev,
            requires_confirmation: true,
            fields: vec![
                txt("artifact_id", "ID Rôle", entry_id, true, "Identifiant rôle"),
                txt("version", "Version", "1", false, "Version"),
                txt("reason", "Motif", "Décision registre TUI", false, "Motif"),
            ],
        },
        _ => return None,
    })
}

pub(super) fn spec_knowledge_intent(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let intent = state.spaces.knowledge.active_intent;
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::DeclareWorkIntent => CommandSpec {
            summary: "Déclarer une intention de travail préalable à la création/discovery",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                enum_f(
                    "category",
                    "Catégorie",
                    "technical_resource",
                    &[
                        "skill",
                        "role",
                        "workflow",
                        "automation",
                        "technical_resource",
                    ],
                    "Type",
                ),
                txt(
                    "objective",
                    "Objectif",
                    "Vérifier ressources existantes",
                    true,
                    "Texte non vide",
                ),
            ],
        },
        OperationName::DiscoverResources => {
            let iid = intent.map(|(id, _)| id);
            let irev = intent.map_or(1, |(_, r)| r);
            CommandSpec {
                summary: "Rechercher les ressources existantes liées à l'intention active",
                project_id: pid,
                aggregate_id: fresh,
                expected_revision: Revision::INITIAL,
                requires_confirmation: false,
                fields: vec![
                    uuid_f(
                        "intent_id",
                        "ID intention",
                        &opt_uuid_str(iid),
                        true,
                        "UUID intention",
                    ),
                    int_f(
                        "intent_revision",
                        "Rév intention",
                        i64::try_from(irev).unwrap_or(1),
                        1,
                        999_999,
                        true,
                        "Révision >= 1",
                    ),
                    txt("query", "Requête", "*", true, "Motif de recherche"),
                ],
            }
        }
        _ => return None,
    })
}

pub(super) fn spec_knowledge_decision(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::RecordDiscoveryDecision {
        return None;
    }
    let pid = opt_project(state);
    let intent = state.spaces.knowledge.active_intent;
    let fresh = crate::backend::fresh_uuid();
    let iid = intent.map(|(id, _)| id);
    let irev = intent.map_or(1, |(_, r)| r);
    let qid = state
        .spaces
        .knowledge
        .last_query_id
        .filter(|q| Some(*q) != iid);
    Some(CommandSpec {
        summary: "Enregistrer la décision pré-création durable (create / new)",
        project_id: pid,
        aggregate_id: fresh,
        expected_revision: Revision::INITIAL,
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "intent_id",
                "ID intention",
                &opt_uuid_str(iid),
                true,
                "UUID intention",
            ),
            int_f(
                "intent_revision",
                "Rév intention",
                i64::try_from(irev).unwrap_or(1),
                1,
                999_999,
                true,
                "Révision",
            ),
            uuid_f(
                "query_id",
                "ID requête",
                &opt_uuid_str(qid),
                true,
                "Distinct de intent_id",
            ),
            txt(
                "justification",
                "Justification",
                "Création justifiée après inspection",
                true,
                "Motif non vide",
            ),
            int_f(
                "expected_catalog_revision",
                "Rév catalogue",
                i64::try_from(state.spaces.knowledge.catalog_revision).unwrap_or(0),
                0,
                999_999,
                true,
                "Révision catalogue",
            ),
        ],
    })
}

pub(super) fn spec_knowledge_receipt(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::AttachDiscoveryReceipt {
        return None;
    }
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();
    Some(CommandSpec {
        summary: "Rattacher un reçu de discovery immuable à une cible",
        project_id: pid,
        aggregate_id: fresh,
        expected_revision: Revision::new(1),
        requires_confirmation: false,
        fields: vec![
            uuid_f(
                "discovery_receipt_id",
                "ID reçu discovery",
                "",
                true,
                "UUID du reçu",
            ),
            enum_f(
                "use_kind",
                "Nature d'usage",
                "authorization",
                &[
                    "authorization",
                    "creation_observation",
                    "completion_revalidation",
                ],
                "Usage",
            ),
            txt(
                "target_kind",
                "Type cible",
                "workflow",
                true,
                "workflow/skill/role",
            ),
            txt(
                "target_id",
                "ID cible",
                "demo.workflow",
                true,
                "Identifiant cible",
            ),
        ],
    })
}

pub(super) fn spec_knowledge_index_assign(
    state: &TuiState,
    op: OperationName,
) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::RebuildIndex => CommandSpec {
            summary: "Reconstruire l'index local de connaissances",
            project_id: pid,
            aggregate_id: pid.map_or(fresh, |id| id.as_uuid()),
            expected_revision: Revision::new(1),
            requires_confirmation: true,
            fields: vec![
                enum_f(
                    "scope",
                    "Portée",
                    "project",
                    &["all", "project", "snapshot"],
                    "Portée",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Réindexation manuelle TUI",
                    false,
                    "Motif",
                ),
            ],
        },
        OperationName::AssignResource => CommandSpec {
            summary: "Affecter une ressource documentaire épinglée",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "connector_account_id",
                    "Compte connecteur",
                    "acc-default",
                    true,
                    "Compte source",
                ),
                txt("resource_id", "ID ressource", "res-1", true, "Ressource"),
                enum_f(
                    "access_mode",
                    "Accès",
                    "read_only",
                    &["read_only", "read_snapshot_pinned"],
                    "Mode accès",
                ),
            ],
        },
        OperationName::AssignDocumentScope => CommandSpec {
            summary: "Déclarer une portée documentaire (dossier/racine autorisée)",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "root",
                    "Racine documentaire",
                    "/Specs",
                    true,
                    "Chemin racine",
                ),
                enum_f(
                    "access_mode",
                    "Accès",
                    "read_only",
                    &["read_only", "read_snapshot_pinned"],
                    "Mode accès",
                ),
            ],
        },
        _ => return None,
    })
}

pub(super) fn spec_knowledge_watch_refresh(
    state: &TuiState,
    op: OperationName,
) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::ConfigureWatch => CommandSpec {
            summary: "Configurer la fréquence bornée de veille d'un connecteur (30..=86400s)",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "connector_account_id",
                    "Compte connecteur",
                    "acc-default",
                    true,
                    "Compte surveillé",
                ),
                int_f(
                    "poll_interval_s",
                    "Intervalle (s)",
                    300,
                    30,
                    86_400,
                    true,
                    "30..=86400 secondes",
                ),
                enum_f(
                    "state",
                    "État",
                    "active",
                    &["active", "paused"],
                    "État veille",
                ),
            ],
        },
        OperationName::RemoveAssignment => CommandSpec {
            summary: "Retirer une affectation documentaire existante",
            project_id: pid,
            aggregate_id: Uuid::nil(),
            expected_revision: Revision::new(1),
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "assignment_id",
                    "ID affectation",
                    "",
                    true,
                    "UUID affectation cible",
                ),
                txt("reason", "Motif", "Retrait TUI", false, "Motif"),
            ],
        },
        OperationName::RefreshResource => {
            let conn_id = state
                .spaces
                .settings
                .connectors
                .get(state.spaces.settings.selected_connector)
                .map_or("", |c| c.account_id.as_str());
            let res_id = state
                .spaces
                .knowledge
                .items
                .get(state.spaces.knowledge.selected)
                .map_or("", |item| item.id.as_str());
            CommandSpec {
                summary: "Rafraîchir une ressource ou un compte documentaire",
                project_id: pid,
                aggregate_id: fresh,
                expected_revision: Revision::new(1),
                requires_confirmation: false,
                fields: vec![
                    txt(
                        "connector_account_id",
                        "Compte connecteur",
                        conn_id,
                        false,
                        "Compte",
                    ),
                    txt("resource_id", "ID ressource", res_id, false, "Ressource"),
                    enum_f(
                        "mode",
                        "Mode",
                        "delta_sync",
                        &["delta_sync", "snapshot_refresh"],
                        "Synchronisation",
                    ),
                ],
            }
        }
        _ => return None,
    })
}

pub(super) fn spec_reports(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    match op {
        OperationName::CreateReportSnapshot => Some(spec_create_report_snapshot(pid)),
        OperationName::ExportReport => Some(spec_export_report(state, pid)),
        OperationName::ExportBundle => Some(spec_export_bundle(pid)),
        _ => None,
    }
}

fn spec_create_report_snapshot(pid: Option<ProjectId>) -> CommandSpec {
    CommandSpec {
        summary: "Générer un snapshot transactionnel de rapport sans synthèse modèle implicite",
        project_id: pid,
        aggregate_id: crate::backend::fresh_uuid(),
        expected_revision: Revision::INITIAL,
        requires_confirmation: false,
        fields: vec![
            enum_f(
                "scope",
                "Portée",
                "project",
                &["project", "run", "mission", "automation"],
                "Portée",
            ),
            enum_f(
                "subject_kind",
                "Type sujet",
                "project",
                &["project", "run", "mission", "automation"],
                "Catégorie sujet",
            ),
            txt(
                "subject_id",
                "ID sujet",
                &opt_uuid_str(pid.map(|id| id.as_uuid())),
                false,
                "Identifiant sujet",
            ),
            enum_f(
                "format",
                "Format",
                "json",
                &["json", "markdown", "html"],
                "Format",
            ),
        ],
    }
}

fn spec_export_report(state: &TuiState, pid: Option<ProjectId>) -> CommandSpec {
    let rep = state
        .spaces
        .reports
        .reports
        .get(state.spaces.reports.selected);
    let agg = rep
        .and_then(|r| r.report_id.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let rid = opt_uuid_str(agg);
    CommandSpec {
        summary: "Exporter le rapport sélectionné avec ses références de preuves",
        project_id: pid,
        aggregate_id: agg.unwrap_or_else(Uuid::nil),
        expected_revision: rep.map_or(Revision::new(1), |r| r.revision),
        requires_confirmation: true,
        fields: vec![
            uuid_f("report_id", "ID rapport", &rid, true, "UUID rapport cible"),
            enum_f(
                "format",
                "Format",
                "markdown",
                &["json", "markdown", "html"],
                "Format export",
            ),
            bool_f(
                "include_evidence_refs",
                "Inclure preuves",
                true,
                "true/false",
            ),
        ],
    }
}

fn spec_export_bundle(pid: Option<ProjectId>) -> CommandSpec {
    CommandSpec {
        summary: "Exporter un bundle versionné et ses dépendances",
        project_id: pid,
        aggregate_id: crate::backend::fresh_uuid(),
        expected_revision: Revision::new(1),
        requires_confirmation: true,
        fields: vec![
            txt(
                "kind",
                "Type entité",
                "workflow_version",
                true,
                "workflow_version/skill/role",
            ),
            txt("id", "ID cible", "demo.workflow", true, "Identifiant exact"),
            enum_f(
                "format",
                "Format",
                "json",
                &["json", "markdown", "html"],
                "Format",
            ),
            bool_f(
                "include_dependencies",
                "Inclure dépendances",
                true,
                "true/false",
            ),
        ],
    }
}

pub(super) fn spec_terminal_acquire(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::AcquireTerminal {
        return None;
    }
    let pid = opt_project(state);
    let proj_rev = ctx_project_rev(state, pid).as_u64().max(1);
    let mission_id = opt_mission(state).map(|(id, _)| id);
    let proc_entry = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process);
    let fresh = crate::backend::fresh_uuid();
    let tid = proc_entry.map_or("", |p| p.terminal_id.as_str());
    let prun = proc_entry.map_or("", |p| p.process_run_uuid.as_str());
    let (mode, agg) = if let Some(p) = proc_entry {
        (
            "registered",
            p.terminal_id
                .parse::<Uuid>()
                .unwrap_or_else(|_| Uuid::nil()),
        )
    } else {
        ("new_allocation", fresh)
    };
    Some(CommandSpec {
        summary: "Acquérir un bail PTY exclusif ou allouer un terminal supervisé",
        project_id: pid,
        aggregate_id: agg,
        expected_revision: proc_entry.map_or(Revision::INITIAL, |p| p.revision),
        requires_confirmation: false,
        fields: vec![
            enum_f(
                "mode",
                "Mode",
                mode,
                &["registered", "new_allocation"],
                "Enregistré vs nouveau",
            ),
            uuid_f(
                "terminal_id",
                "ID terminal",
                tid,
                false,
                "Requis si registered",
            ),
            uuid_f(
                "process_run_uuid",
                "UUID exécution",
                prun,
                false,
                "Requis si registered",
            ),
            uuid_f(
                "mission_id",
                "ID mission",
                &opt_uuid_str(mission_id),
                false,
                "UUID mission active (si new_allocation)",
            ),
            int_f(
                "scope_revision",
                "Rév projet",
                i64::try_from(proj_rev).unwrap_or(1),
                1,
                999_999,
                false,
                "Révision projet attendue",
            ),
            txt(
                "program",
                "Programme",
                "/bin/sh",
                false,
                "Chemin absolu si new_allocation",
            ),
            txt("cwd", "Répertoire", ".", false, "Sous-répertoire projet"),
        ],
    })
}

pub(super) fn spec_terminal_input(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::SendTerminalInput {
        return None;
    }
    let pid = opt_project(state);
    let term = &state.spaces.terminals;
    let proc_entry = term.processes.get(term.selected_process);
    let tid = proc_entry.map_or("", |p| p.terminal_id.as_str());
    let prun = proc_entry.map_or("", |p| p.process_run_uuid.as_str());
    let lid = proc_entry.and_then(|p| p.lease_id.as_deref()).unwrap_or("");
    let seq = i64::try_from(proc_entry.map_or(1, |p| p.input_seq.max(1))).unwrap_or(1);
    let initial_input = if term.terminal_input_draft.is_empty() {
        "status\n"
    } else {
        term.terminal_input_draft.as_str()
    };
    Some(CommandSpec {
        summary: "Envoyer une entrée PTY sous lease et fence (aucun retry automatique)",
        project_id: pid,
        aggregate_id: tid.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil()),
        expected_revision: proc_entry.map_or(Revision::new(1), |p| p.revision),
        requires_confirmation: false,
        fields: vec![
            uuid_f("terminal_id", "ID terminal", tid, true, "UUID terminal"),
            uuid_f(
                "process_run_uuid",
                "UUID exécution",
                prun,
                true,
                "UUID processus",
            ),
            uuid_f("lease_id", "ID lease", lid, true, "Lease actif"),
            int_f(
                "fence",
                "Fence",
                i64::try_from(proc_entry.map_or(1, |p| p.fence.max(1))).unwrap_or(1),
                1,
                i64::MAX,
                true,
                "Barrière",
            ),
            int_f(
                "input_seq",
                "Séquence input",
                seq,
                1,
                i64::MAX,
                true,
                "Compteur monotone par processus",
            ),
            txt(
                "input",
                "Texte à envoyer",
                initial_input,
                true,
                "Encodé en octets UTF-8",
            ),
        ],
    })
}

pub(super) fn spec_terminal_resize_release(
    state: &TuiState,
    op: OperationName,
) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let proc_entry = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process);
    let tid = proc_entry.map_or("", |p| p.terminal_id.as_str());
    let prun = proc_entry.map_or("", |p| p.process_run_uuid.as_str());
    let lid = proc_entry.and_then(|p| p.lease_id.as_deref()).unwrap_or("");
    let agg = tid.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil());
    let rev = proc_entry.map_or(Revision::new(1), |p| p.revision);
    let fence = i64::try_from(proc_entry.map_or(1, |p| p.fence.max(1))).unwrap_or(1);
    let base_fields = || {
        vec![
            uuid_f("terminal_id", "ID terminal", tid, true, "UUID terminal"),
            uuid_f(
                "process_run_uuid",
                "UUID exécution",
                prun,
                true,
                "UUID processus",
            ),
            uuid_f("lease_id", "ID lease", lid, true, "Lease actif"),
            int_f("fence", "Fence", fence, 1, i64::MAX, true, "Barrière"),
        ]
    };

    match op {
        OperationName::ResizeTerminal => {
            let mut fields = base_fields();
            fields.push(int_f("rows", "Lignes", 24, 5, 200, true, "Hauteur PTY"));
            fields.push(int_f("cols", "Colonnes", 100, 20, 400, true, "Largeur PTY"));
            Some(CommandSpec {
                summary: "Redimensionner le PTY sous lease et fence détenus",
                project_id: pid,
                aggregate_id: agg,
                expected_revision: rev,
                requires_confirmation: false,
                fields,
            })
        }
        OperationName::ReleaseTerminal => Some(CommandSpec {
            summary: "Libérer le lease exclusif sans arrêter le processus",
            project_id: pid,
            aggregate_id: agg,
            expected_revision: rev,
            requires_confirmation: false,
            fields: base_fields(),
        }),
        _ => None,
    }
}

pub(super) fn spec_terminals_process(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let proc_entry = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process);
    let uncertain = state
        .spaces
        .terminals
        .uncertain_actions
        .get(state.spaces.terminals.selected_uncertain)
        .filter(|u| u.kind == crate::spaces::terminals::UncertainEntryKind::BrokerAction)
        .or_else(|| {
            state
                .spaces
                .terminals
                .uncertain_actions
                .iter()
                .find(|u| u.kind == crate::spaces::terminals::UncertainEntryKind::BrokerAction)
        });

    Some(match op {
        OperationName::StopProcess => {
            let tid = proc_entry.map_or("", |p| p.terminal_id.as_str());
            CommandSpec {
                summary: "Arrêter proprement le processus supervisé sélectionné",
                project_id: pid,
                aggregate_id: tid.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil()),
                expected_revision: proc_entry.map_or(Revision::new(1), |p| p.revision),
                requires_confirmation: true,
                fields: vec![
                    uuid_f("terminal_id", "ID terminal", tid, true, "UUID terminal"),
                    txt("reason", "Motif", "Arrêt demandé depuis TUI", true, "Motif"),
                ],
            }
        }
        OperationName::ReconcileProcess => {
            let tid = proc_entry.map_or("", |p| p.terminal_id.as_str());
            let prun = proc_entry.map_or("", |p| p.process_run_uuid.as_str());
            let action_id = uncertain.map_or("", |u| u.action_id.as_str());
            let dispatch = uncertain
                .and_then(|u| u.last_dispatch_id.as_deref())
                .unwrap_or("");
            CommandSpec {
                summary: "Attester une libération PTY incertaine sans retry aveugle",
                project_id: pid,
                aggregate_id: tid.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil()),
                expected_revision: proc_entry.map_or(Revision::new(1), |p| p.revision),
                requires_confirmation: true,
                fields: vec![
                    uuid_f(
                        "terminal_id",
                        "ID terminal",
                        tid,
                        true,
                        "UUID terminal non nul",
                    ),
                    uuid_f(
                        "process_run_uuid",
                        "UUID exécution",
                        prun,
                        true,
                        "UUID run physique",
                    ),
                    uuid_f(
                        "source_action_id",
                        "ID action source",
                        action_id,
                        true,
                        "UUID action",
                    ),
                    uuid_f(
                        "source_dispatch_id",
                        "ID dispatch source",
                        dispatch,
                        true,
                        "UUID dispatch",
                    ),
                ],
            }
        }
        _ => return None,
    })
}

pub(super) fn spec_connectors(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let conn = state
        .spaces
        .settings
        .connectors
        .get(state.spaces.settings.selected_connector);
    let fresh = crate::backend::fresh_uuid();

    match op {
        OperationName::ConnectAccount => Some(spec_connect_account(state, conn, fresh)),
        OperationName::CancelAccountConnection
        | OperationName::DisconnectAccount
        | OperationName::TestConnectorAccount => {
            let cid = conn.map_or("", |c| c.account_id.as_str());
            Some(CommandSpec {
                summary: "Gérer ou tester la connexion du compte connecteur sélectionné",
                project_id: state.spaces.overview.selected_project,
                aggregate_id: cid.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil()),
                expected_revision: conn.map_or(Revision::new(1), |c| c.revision),
                requires_confirmation: op != OperationName::TestConnectorAccount,
                fields: vec![
                    txt("account_id", "ID compte", cid, true, "Identifiant compte"),
                    txt("reason", "Motif", "Action connecteur TUI", false, "Motif"),
                ],
            })
        }
        _ => None,
    }
}

fn spec_connect_account(
    state: &TuiState,
    conn: Option<&crate::spaces::settings::ConnectorView>,
    fresh: Uuid,
) -> CommandSpec {
    let provider = conn.map_or("google_drive", |c| match c.provider.as_str() {
        "onedrive" => "microsoft_graph",
        other => other,
    });
    let extras = conn.and_then(|c| state.spaces.settings.connector_extras.get(&c.account_id));
    let is_secret_ref = provider == "notion"
        || conn.is_some_and(|c| canonical_connector_auth_mode(&c.auth_mode) == "secret_ref")
        || extras.and_then(|e| e.secret_ref_id.as_ref()).is_some();
    let default_auth = if is_secret_ref {
        "secret_ref"
    } else {
        "oauth_pkce"
    };
    let default_profile_ref = extras.and_then(|e| e.profile_ref.as_deref()).unwrap_or("");
    let default_client_profile = canonical_connector_client_profile(
        extras.and_then(|e| e.client_profile.as_deref()),
        (!default_profile_ref.is_empty()).then_some(default_profile_ref),
        is_secret_ref,
    );
    let default_secret_ref = extras
        .and_then(|e| e.secret_ref_id.as_deref())
        .unwrap_or("");
    let (aggregate_id, expected_revision) = if is_secret_ref {
        (
            conn.and_then(|c| c.account_id.parse::<Uuid>().ok())
                .unwrap_or(fresh),
            conn.map_or(Revision::INITIAL, |c| c.revision),
        )
    } else {
        (fresh, Revision::INITIAL)
    };
    CommandSpec {
        summary: "Initier la connexion OAuth PKCE ou SecretRef d'un connecteur",
        project_id: state.spaces.overview.selected_project,
        aggregate_id,
        expected_revision,
        requires_confirmation: true,
        fields: vec![
            enum_f(
                "provider",
                "Fournisseur",
                provider,
                &["google_drive", "microsoft_graph", "notion", "mcp"],
                "Fournisseur",
            ),
            enum_f(
                "auth_mode",
                "Mode auth",
                default_auth,
                &["oauth_pkce", "secret_ref"],
                "oauth_pkce ou secret_ref",
            ),
            enum_f(
                "client_profile",
                "Profil client",
                default_client_profile,
                &["ovpt_official", "bring_your_own", "internal_token"],
                "ovpt_official | bring_your_own | internal_token",
            ),
            txt(
                "profile_ref",
                "Réf profil (BYO)",
                default_profile_ref,
                false,
                "Requis si bring_your_own",
            ),
            txt(
                "secret_ref_id",
                "ID SecretRef",
                default_secret_ref,
                false,
                "Requis si auth_mode=secret_ref",
            ),
        ],
    }
}

pub(super) fn spec_providers(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let prof = state
        .spaces
        .settings
        .providers
        .get(state.spaces.settings.selected_provider);
    match op {
        OperationName::SetProviderProfile => Some(spec_set_provider_profile(state, prof)),
        OperationName::TestProviderProfile => Some(spec_test_provider_profile(state, prof)),
        _ => None,
    }
}

fn provider_tls_and_secret_fields(secret_ref: &str) -> Vec<super::CommandFormField> {
    vec![
        txt(
            "secret_ref",
            "SecretRef",
            secret_ref,
            false,
            "Référence opaque (requis si external_cloud)",
        ),
        txt(
            "ca_cert_file",
            "CA PEM (TLS)",
            "",
            false,
            "Chemin bundle CA PEM privée (auto-hébergé)",
        ),
        txt(
            "client_cert_file",
            "Cert client mTLS",
            "",
            false,
            "Chemin certificat client PEM (avec clé)",
        ),
        txt(
            "client_key_file",
            "Clé client mTLS",
            "",
            false,
            "Chemin clé privée PEM 0600 (avec cert)",
        ),
    ]
}

fn provider_core_fields(
    agg: Uuid,
    default_kind: &str,
    default_model: &str,
    default_endpoint: &str,
    default_placement: &str,
    default_locality: &str,
    default_inflight: i64,
) -> Vec<super::CommandFormField> {
    vec![
        uuid_f(
            "profile_id",
            "ID profil",
            &agg.to_string(),
            false,
            "UUID cible de profil",
        ),
        enum_f(
            "provider_kind",
            "Fournisseur",
            default_kind,
            &ALL_PROVIDER_KINDS,
            "Preset ADR-28 (20 fournisseurs)",
        ),
        txt(
            "model",
            "Modèle",
            default_model,
            true,
            "Identifiant modèle libre (catalogue, preview ou LoRA)",
        ),
        txt(
            "endpoint",
            "Endpoint",
            default_endpoint,
            false,
            "Vide = défaut du preset (HTTPS hors loopback)",
        ),
        enum_f(
            "placement_class",
            "Placement",
            default_placement,
            &[
                "auto",
                "local_loopback",
                "self_hosted_private",
                "external_cloud",
            ],
            "auto | local_loopback | self_hosted_private | external_cloud",
        ),
        enum_f(
            "locality",
            "Localité",
            default_locality,
            &["local_only", "approved_remote"],
            "local_only interdit tout repli distant",
        ),
        int_f(
            "max_inflight",
            "Concurrence max",
            default_inflight,
            1,
            50,
            false,
            "1 (local) à 50 (self-hosted/cloud)",
        ),
    ]
}

fn spec_set_provider_profile(
    state: &TuiState,
    prof: Option<&crate::spaces::settings::ProviderProfileView>,
) -> CommandSpec {
    let agg = prof
        .and_then(|p| p.profile_id.parse::<Uuid>().ok())
        .unwrap_or_else(crate::backend::fresh_uuid);
    let default_kind = prof
        .map(|p| p.provider_kind.as_str())
        .filter(|k| ALL_PROVIDER_KINDS.contains(k))
        .unwrap_or("ollama");
    let preset = provider_profile_preset(default_kind);
    let extras = prof.and_then(|p| state.spaces.settings.provider_extras.get(&p.profile_id));
    let default_locality = prof
        .and_then(|p| p.data_locality.as_deref())
        .filter(|l| matches!(*l, "local_only" | "approved_remote"))
        .unwrap_or(if preset.is_local {
            "local_only"
        } else {
            "approved_remote"
        });
    let default_placement = prof
        .and_then(|p| p.placement.as_deref())
        .filter(|p| {
            matches!(
                *p,
                "local_loopback" | "self_hosted_private" | "external_cloud"
            )
        })
        .unwrap_or("auto");
    let default_endpoint = extras.and_then(|e| e.endpoint.as_deref()).unwrap_or("");
    let default_inflight = i64::try_from(
        extras
            .and_then(|e| e.max_inflight)
            .unwrap_or(preset.default_max_inflight),
    )
    .unwrap_or(1);
    let mut fields = provider_core_fields(
        agg,
        default_kind,
        prof.map_or(preset.default_model, |p| p.model.as_str()),
        default_endpoint,
        default_placement,
        default_locality,
        default_inflight,
    );
    fields.extend(provider_tls_and_secret_fields(
        prof.and_then(|p| p.secret_ref.as_deref()).unwrap_or(""),
    ));
    CommandSpec {
        summary: "Enregistrer ou mettre à jour un profil fournisseur ADR-28 (20 presets, modèle libre, TLS CA/mTLS, zéro secret)",
        project_id: state.spaces.overview.selected_project,
        aggregate_id: agg,
        expected_revision: prof.map_or(Revision::INITIAL, |p| p.revision),
        requires_confirmation: true,
        fields,
    }
}

fn spec_test_provider_profile(
    state: &TuiState,
    prof: Option<&crate::spaces::settings::ProviderProfileView>,
) -> CommandSpec {
    let pid_str = prof.map_or("", |p| p.profile_id.as_str());
    let default_locality = prof
        .and_then(|p| p.data_locality.as_deref())
        .filter(|l| matches!(*l, "local_only" | "approved_remote"))
        .unwrap_or("local_only");
    CommandSpec {
        summary: "Exécuter une sonde bornée sur le profil fournisseur (validate_config / connect / inventory / generation_probe)",
        project_id: state.spaces.overview.selected_project,
        aggregate_id: pid_str.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil()),
        expected_revision: prof.map_or(Revision::new(1), |p| p.revision),
        requires_confirmation: false,
        fields: vec![
            txt(
                "profile_id",
                "ID profil",
                pid_str,
                true,
                "Identifiant du profil cible",
            ),
            int_f(
                "profile_version",
                "Version",
                i64::try_from(prof.map_or(1, |p| p.profile_version)).unwrap_or(1),
                1,
                999,
                true,
                "Version",
            ),
            enum_f(
                "phase",
                "Phase sonde",
                "validate_config",
                &[
                    "validate_config",
                    "connect",
                    "inventory",
                    "generation_probe",
                ],
                "validate_config | connect | inventory | generation_probe",
            ),
            enum_f(
                "locality",
                "Localité",
                default_locality,
                &["local_only", "approved_remote"],
                "Localité",
            ),
            txt(
                "mandate_ref",
                "Mandat / reçu",
                "",
                false,
                "Référence mandat ou reçu de configuration",
            ),
        ],
    }
}

pub(super) fn spec_policy_and_settings(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let lineage = ctx_lineage(state);

    Some(match op {
        OperationName::SetPolicy => CommandSpec {
            summary: "Basculer la politique de sécurité et d'isolation effective",
            project_id: None,
            aggregate_id: lineage,
            expected_revision: state.spaces.settings.policy_revision,
            requires_confirmation: true,
            fields: vec![
                enum_f(
                    "isolation_mode",
                    "Isolation",
                    "strict",
                    &["standard", "strict"],
                    "standard vs strict",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Changement explicite depuis TUI",
                    true,
                    "Justification",
                ),
            ],
        },
        OperationName::ConfigureGuard => spec_configure_guard(state, lineage),
        OperationName::SetSettings => CommandSpec {
            summary: "Régler la capacité d'admission (défaut 5 / plafond 50) et la réserve contrôle",
            project_id: None,
            aggregate_id: lineage,
            expected_revision: state.spaces.settings.settings_revision,
            requires_confirmation: true,
            fields: vec![
                int_f(
                    "max_active_executions",
                    "Slots admission (1..50)",
                    i64::try_from(state.spaces.settings.execution_pool_limit.unwrap_or(5))
                        .unwrap_or(5),
                    1,
                    50,
                    true,
                    "Défaut 5, max 50",
                ),
                enum_f(
                    "control_reserve_mode",
                    "Mode réserve",
                    &state.spaces.settings.execution_pool.control_reserve_mode,
                    &["soft", "hard"],
                    "soft/hard",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_configure_guard(state: &TuiState, lineage: Uuid) -> CommandSpec {
    let cur_mode = state
        .spaces
        .settings
        .guard_health
        .guard_mode
        .as_deref()
        .filter(|m| matches!(*m, "broker_only" | "guard_optional" | "guard_required"))
        .unwrap_or("broker_only");
    let cur_map = if cur_mode == "broker_only" {
        "none_accepted"
    } else {
        state
            .spaces
            .settings
            .guard_health
            .guard_mapping_profile
            .as_deref()
            .filter(|p| !p.trim().is_empty() && *p != "unverified" && *p != "none_accepted")
            .unwrap_or("unleash.guard_mapping.approval_v1")
    };
    let default_fallback = if cur_mode == "guard_optional" {
        "policy.local.fallback.v1"
    } else {
        ""
    };
    let default_transport = if cur_mode == "broker_only" {
        "none"
    } else {
        "https_tls"
    };
    CommandSpec {
        summary: "Configurer AI-Guard (mode, transport, endpoint, SecretRef et mapping)",
        project_id: None,
        aggregate_id: lineage,
        expected_revision: state.spaces.settings.policy_revision,
        requires_confirmation: true,
        fields: vec![
            enum_f(
                "guard_mode",
                "Mode AI-Guard",
                cur_mode,
                &["broker_only", "guard_optional", "guard_required"],
                "broker_only | guard_optional | guard_required",
            ),
            enum_f(
                "transport",
                "Transport",
                default_transport,
                &["none", "https_tls", "https_mtls"],
                "none | https_tls | https_mtls",
            ),
            txt(
                "endpoint",
                "Endpoint",
                "",
                false,
                "Requis si guard_optional / guard_required",
            ),
            txt(
                "secret_ref_id",
                "Réf secret (SecretRef)",
                "",
                false,
                "Référence opaque optionnelle",
            ),
            txt(
                "fallback_policy_ref",
                "Politique de repli",
                default_fallback,
                false,
                "Requis si guard_optional (policy.local.fallback.v1)",
            ),
            txt(
                "guard_mapping_profile",
                "Profil mapping",
                cur_map,
                true,
                "none_accepted ou unleash.guard_mapping.approval_v1",
            ),
            txt(
                "reason",
                "Motif",
                "Configuration AI-Guard TUI",
                true,
                "Justification",
            ),
        ],
    }
}

pub(super) fn spec_secrets_specs(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let prof = state
        .spaces
        .settings
        .providers
        .get(state.spaces.settings.selected_provider);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::SetSecretReference => CommandSpec {
            summary: "Lier une référence opaque SecretRef déjà importée",
            project_id: state.spaces.overview.selected_project,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "opaque_secret_ref",
                    "SecretRef opaque",
                    prof.and_then(|p| p.secret_ref.as_deref()).unwrap_or(""),
                    true,
                    "Référence opaque sans valeur en clair",
                ),
                txt(
                    "target_kind",
                    "Type cible",
                    "provider_profile",
                    true,
                    "provider_profile/connector_account",
                ),
                txt(
                    "target_id",
                    "ID cible",
                    prof.map_or("", |p| p.profile_id.as_str()),
                    true,
                    "Identifiant cible",
                ),
            ],
        },
        OperationName::RevokeSecretReference => CommandSpec {
            summary: "Révoquer une référence opaque SecretRef",
            project_id: state.spaces.overview.selected_project,
            aggregate_id: fresh,
            expected_revision: Revision::new(1),
            requires_confirmation: true,
            fields: vec![
                txt(
                    "secret_ref_id",
                    "ID SecretRef",
                    prof.and_then(|p| p.secret_ref.as_deref()).unwrap_or(""),
                    true,
                    "Référence",
                ),
                enum_f(
                    "revocation",
                    "Portée",
                    "local_only",
                    &["local_only", "local_and_remote"],
                    "Portée",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Révocation demandée par l'opérateur",
                    false,
                    "Motif",
                ),
            ],
        },
        _ => return None,
    })
}

pub(super) fn spec_action_approval_spec(
    state: &TuiState,
    op: OperationName,
) -> Option<CommandSpec> {
    if op != OperationName::ResolveActionApproval {
        return None;
    }
    let approval = state.spaces.terminals.selected_approval_entry();
    let aid_str = approval.map_or("", |a| a.action_id.as_str());
    let agg = aid_str.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil());
    let scope = approval.map_or("external_dispatch", |a| a.approval_scope.as_str());
    let digest = approval.map_or("", |a| a.payload_digest.as_str());
    let rev = approval.map_or(Revision::new(1), |a| a.revision);
    let proj = approval
        .and_then(|a| a.project_id)
        .or(state.spaces.overview.selected_project);
    Some(CommandSpec {
        summary: "Approuver ou refuser une action externe AI-Guard sur digest exact",
        project_id: proj,
        aggregate_id: agg,
        expected_revision: rev,
        requires_confirmation: true,
        fields: vec![
            uuid_f("action_id", "ID action", aid_str, true, "UUID action"),
            txt("approval_scope", "Périmètre", scope, true, "Portée exacte"),
            sha_f(
                "payload_digest",
                "Digest payload",
                digest,
                true,
                "sha256:...",
            ),
            enum_f(
                "decision",
                "Décision",
                "approve",
                &["approve", "deny"],
                "approve/deny",
            ),
            txt(
                "reason",
                "Motif",
                "Revue humaine AI-Guard",
                true,
                "Justification",
            ),
        ],
    })
}

pub(super) fn spec_action_reconcile_outcome(
    state: &TuiState,
    op: OperationName,
) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let uncertain = state
        .spaces
        .terminals
        .uncertain_actions
        .get(state.spaces.terminals.selected_uncertain)
        .filter(|u| u.kind == crate::spaces::terminals::UncertainEntryKind::BrokerAction)
        .or_else(|| {
            state
                .spaces
                .terminals
                .uncertain_actions
                .iter()
                .find(|u| u.kind == crate::spaces::terminals::UncertainEntryKind::BrokerAction)
        });
    let aid = uncertain.and_then(|u| u.action_id.parse::<Uuid>().ok());
    let rev = uncertain.map_or(Revision::new(1), |u| u.revision);

    Some(match op {
        OperationName::ReconcileAction => CommandSpec {
            summary: "Réconcilier manuellement une action OutcomeUnknown sans retry aveugle",
            project_id: pid,
            aggregate_id: aid.unwrap_or_else(Uuid::nil),
            expected_revision: rev,
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "action_id",
                    "ID action",
                    &opt_uuid_str(aid),
                    true,
                    "UUID action",
                ),
                enum_f(
                    "outcome",
                    "Issue observée",
                    "unknown",
                    &[
                        "confirmed_success",
                        "confirmed_failure_no_effect",
                        "still_running",
                        "conflict",
                        "unknown",
                        "observation_unavailable",
                    ],
                    "Observation",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Inspection humaine sans retry auto",
                    true,
                    "Justification",
                ),
            ],
        },
        OperationName::ResolveActionOutcome => CommandSpec {
            summary: "Statuer explicitement sur une issue incertaine documentée",
            project_id: pid,
            aggregate_id: aid.unwrap_or_else(Uuid::nil),
            expected_revision: rev,
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "action_id",
                    "ID action",
                    &opt_uuid_str(aid),
                    true,
                    "UUID action",
                ),
                enum_f(
                    "disposition",
                    "Disposition",
                    "acknowledge_unknown",
                    &[
                        "acknowledge_unknown",
                        "confirmed_external_failure",
                        "compensated",
                    ],
                    "Disposition",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Disposition humaine enregistrée",
                    true,
                    "Justification",
                ),
            ],
        },
        _ => return None,
    })
}

pub(super) fn spec_authority_subjects(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let lineage = ctx_lineage(state);
    let inv_id = state
        .spaces
        .agents
        .invocations
        .get(state.spaces.agents.selected_invocation)
        .and_then(|i| i.invocation_id.parse::<Uuid>().ok());
    let selected_agent = state
        .spaces
        .agents
        .entries
        .get(state.spaces.agents.selected_agent);
    let agent_governance = selected_agent.and_then(|a| a.governance.as_ref());
    let agent_id = state
        .spaces
        .agents
        .entries
        .get(state.spaces.agents.selected_agent)
        .and_then(|a| a.agent_id.parse::<Uuid>().ok());

    Some(match op {
        OperationName::ResumeRecoveredInvocation => CommandSpec {
            summary: "Reprendre une invocation récupérée après neutralisation vérifiée",
            project_id: pid,
            aggregate_id: inv_id.unwrap_or_else(Uuid::nil),
            expected_revision: Revision::new(1),
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "invocation_id",
                    "ID invocation",
                    &opt_uuid_str(inv_id),
                    true,
                    "UUID invocation",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Neutralisation vérifiée avant reprise",
                    true,
                    "Justification",
                ),
            ],
        },
        OperationName::SuspendSubject
        | OperationName::ResumeSubject
        | OperationName::RevokeSubject => CommandSpec {
            summary: "Suspendre, reprendre ou révoquer l'autorité d'un sujet",
            project_id: pid,
            aggregate_id: agent_id.unwrap_or(lineage),
            expected_revision: Revision::new(
                agent_governance
                    .and_then(|g| g.get("revision"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            ),
            requires_confirmation: true,
            fields: vec![
                txt(
                    "subject_kind",
                    "Type sujet",
                    "agent",
                    true,
                    "agent/principal/project",
                ),
                txt(
                    "subject_id",
                    "ID sujet",
                    &opt_uuid_str(agent_id),
                    true,
                    "Identifiant cible",
                ),
                txt(
                    "scope_kind",
                    "Portée",
                    agent_governance
                        .and_then(|g| g.get("scope_kind"))
                        .and_then(Value::as_str)
                        .unwrap_or(if pid.is_some() { "project" } else { "global" }),
                    true,
                    "Portée exacte de la gouvernance",
                ),
                txt(
                    "scope_id",
                    "Identité de portée",
                    &agent_governance_scope_id(agent_governance, pid),
                    true,
                    "Projet UUID ou global",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Décision sécurité opérateur",
                    true,
                    "Justification",
                ),
            ],
        },
        _ => return None,
    })
}

fn agent_governance_scope_id(governance: Option<&Value>, project: Option<ProjectId>) -> String {
    governance
        .and_then(|g| g.get("scope_id"))
        .and_then(Value::as_str)
        .map_or_else(
            || project.map_or_else(|| "global".into(), |p| p.to_string()),
            str::to_owned,
        )
}

pub(super) fn spec_declassification(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::RecordDeclassificationDecision {
        return None;
    }
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();
    Some(CommandSpec {
        summary: "Enregistrer une décision humaine immuable de déclassification",
        project_id: pid,
        aggregate_id: fresh,
        expected_revision: Revision::INITIAL,
        requires_confirmation: true,
        fields: vec![
            csv_f(
                "sources",
                "Sources",
                "doc:local",
                true,
                "Références sources séparées par virgules ou retours ligne",
            ),
            txt(
                "source_policy",
                "Politique source",
                "project",
                true,
                "Politique avant déclassification (ex. confidential, restricted, project)",
            ),
            txt(
                "target_policy",
                "Politique cible",
                "approved_remote",
                true,
                "Politique après déclassification (ex. project, approved_remote, confidential)",
            ),
            txt(
                "transformation",
                "Transformation",
                "redaction_pii",
                true,
                "Transformation",
            ),
            txt(
                "destination",
                "Destination",
                "approved_remote",
                true,
                "Destination",
            ),
            sha_f("content_digest", "Digest", "", true, "sha256:..."),
            txt("scope", "Portée", "project", true, "Portée"),
            int_f(
                "valid_until_ms",
                "Validité (ms UTC)",
                4_102_444_800_000,
                1_700_000_000_000,
                i64::MAX,
                true,
                "Horodatage futur en millisecondes UTC",
            ),
            txt(
                "justification",
                "Justification",
                "Revue humaine complète",
                true,
                "Obligatoire",
            ),
        ],
    })
}

pub(super) fn spec_backups(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let fresh = crate::backend::fresh_uuid();
    let selected = state.spaces.terminals.selected_backup_entry();
    let backup_id = selected.map_or("", |b| b.backup_id.as_str());
    let backup_agg = backup_id.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil());
    let manifest_path = selected
        .and_then(|b| b.manifest_path.as_deref())
        .unwrap_or("");
    Some(match op {
        OperationName::RequestBackup => CommandSpec {
            summary: "Déclencher une sauvegarde transactionnelle cohérente du ledger",
            project_id: None,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: true,
            fields: vec![],
        },
        OperationName::ValidateBackup => CommandSpec {
            summary: "Vérifier l'intégrité d'un manifeste de sauvegarde",
            project_id: None,
            aggregate_id: backup_agg,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                uuid_f(
                    "backup_id",
                    "ID sauvegarde",
                    backup_id,
                    false,
                    "UUID sauvegarde",
                ),
                txt(
                    "manifest_path",
                    "Chemin manifeste",
                    manifest_path,
                    false,
                    "Chemin autorisé",
                ),
            ],
        },
        OperationName::RestoreBackup => CommandSpec {
            summary: "Restaurer une sauvegarde validée (maintenance exclusive + nouvelle lignée)",
            project_id: None,
            aggregate_id: backup_agg,
            expected_revision: Revision::INITIAL,
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "backup_id",
                    "ID sauvegarde",
                    backup_id,
                    true,
                    "UUID sauvegarde",
                ),
                bool_f(
                    "confirm_exclusive_recovery",
                    "Confirmer restauration exclusive",
                    true,
                    "true obligatoire",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Restauration opérateur",
                    false,
                    "Justification",
                ),
            ],
        },
        _ => return None,
    })
}

pub(super) fn spec_admin_ops(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let lineage = ctx_lineage(state);
    let fresh = crate::backend::fresh_uuid();
    let daemon_rev = if state.spaces.overview_meta.daemon_revision > Revision::INITIAL {
        state.spaces.overview_meta.daemon_revision
    } else {
        state.draft_base_revision
    };
    Some(match op {
        OperationName::PurgeHistory => CommandSpec {
            summary: "Purger l'historique conformément aux bornes minimales de rétention",
            project_id: None,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: true,
            fields: vec![txt(
                "reason",
                "Motif",
                "Purge contrôlée depuis TUI",
                true,
                "Obligatoire",
            )],
        },
        OperationName::StopDaemon => CommandSpec {
            summary: "Arrêter proprement le daemon utilisateur (drain contrôlé)",
            project_id: None,
            aggregate_id: lineage,
            expected_revision: daemon_rev,
            requires_confirmation: true,
            fields: vec![
                txt(
                    "reason",
                    "Motif",
                    "Arrêt daemon demandé depuis TUI",
                    false,
                    "Motif optionnel",
                ),
                int_f(
                    "drain_timeout_ms",
                    "Délai drain (ms)",
                    5000,
                    100,
                    60_000,
                    false,
                    "Millisecondes",
                ),
            ],
        },
        _ => return None,
    })
}
