// SPDX-License-Identifier: Apache-2.0
//! Spécifications de formulaires pour projets, objectifs, missions, démarrage guidé,
//! espaces de travail, agents, workflows et automatisations.

use serde_json::Value;
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::OperationName;
use uuid::Uuid;

use crate::spaces::overview_panel::GuidedSetupDraftState;
use crate::state::TuiState;

use super::fields::{
    bool_f, csv_f, ctx_project_rev, ctx_repo_id, enum_f, int_f, json_f, oid_f,
    opt_distinct_consumer_mission, opt_int_f, opt_mission, opt_project, opt_run, opt_uuid_str,
    sha_f, txt, uuid_f,
};
use super::specs_ops::{
    spec_action_approval_spec, spec_action_reconcile_outcome, spec_admin_ops,
    spec_authority_subjects, spec_backups, spec_connectors, spec_declassification,
    spec_knowledge_decision, spec_knowledge_index_assign, spec_knowledge_intent,
    spec_knowledge_receipt, spec_knowledge_watch_refresh, spec_policy_and_settings, spec_providers,
    spec_reports, spec_role_drafts, spec_role_versions, spec_secrets_specs, spec_skill_drafts,
    spec_skill_eval_pub, spec_terminal_acquire, spec_terminal_input, spec_terminal_resize_release,
    spec_terminals_process,
};
use super::{CommandFormField, CommandSpec};

// ---------------------------------------------------------------------------
// Spécifications des 107 commandes client (`FUN-004`, 58 PAR-*)
// ---------------------------------------------------------------------------

pub(super) fn dynamic_summary_for(state: &TuiState, op: OperationName) -> Option<String> {
    match op {
        OperationName::ValidateBackup => state
            .spaces
            .terminals
            .selected_backup_entry()
            .map(|b| {
                format!(
                    "Sauvegarde sélectionnée : {} [validation: {}] — vérifier intégrité du manifeste",
                    b.backup_id, b.validation_status
                )
            }),
        OperationName::RestoreBackup => state
            .spaces
            .terminals
            .selected_backup_entry()
            .map(|b| {
                format!(
                    "Sauvegarde sélectionnée : {} [validation: {}] (maintenance exclusive + nouvelle lignée)",
                    b.backup_id, b.validation_status
                )
            }),
        OperationName::ResolveActionApproval => state
            .spaces
            .terminals
            .selected_approval_entry()
            .map(|a| {
                format!(
                    "Approbation : {} | cible {} | raison: {} (rev {})",
                    a.approval_scope,
                    a.scope_key,
                    a.reason,
                    a.revision.as_u64()
                )
            }),
        _ => None,
    }
}

pub(super) fn build_spec(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    spec_projects(state, op)
        .or_else(|| spec_goal_create(state, op))
        .or_else(|| spec_goal_revise(state, op))
        .or_else(|| spec_goal_decision(state, op))
        .or_else(|| spec_mission_assign_or_state(state, op))
        .or_else(|| spec_mission_revise(state, op))
        .or_else(|| spec_mission_decision(state, op))
        .or_else(|| spec_guided_setup_create(state, op))
        .or_else(|| spec_guided_setup_save(state, op))
        .or_else(|| spec_guided_setup_verify_apply(state, op))
        .or_else(|| build_spec_ops(state, op))
}

fn build_spec_ops(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    spec_prepare_integration(state, op)
        .or_else(|| spec_workspace_publish_and_retire(state, op))
        .or_else(|| spec_workspace_dependency(state, op))
        .or_else(|| spec_agent_assign(state, op))
        .or_else(|| spec_agent_control(state, op))
        .or_else(|| spec_conversations(state, op))
        .or_else(|| spec_workflow_draft_edit(state, op))
        .or_else(|| spec_workflow_draft_verify(state, op))
        .or_else(|| spec_workflow_publish(state, op))
        .or_else(|| spec_run_lifecycle(state, op))
        .or_else(|| spec_run_decisions(state, op))
        .or_else(|| spec_run_controls(state, op))
        .or_else(|| spec_automation_draft_edit(state, op))
        .or_else(|| spec_automation_draft_eval(state, op))
        .or_else(|| spec_automation_design_pub(state, op))
        .or_else(|| spec_automation_versions(state, op))
        .or_else(|| spec_automation_data(state, op))
        .or_else(|| spec_skill_drafts(state, op))
        .or_else(|| spec_skill_eval_pub(state, op))
        .or_else(|| spec_role_drafts(state, op))
        .or_else(|| spec_role_versions(state, op))
        .or_else(|| spec_knowledge_intent(state, op))
        .or_else(|| spec_knowledge_decision(state, op))
        .or_else(|| spec_knowledge_receipt(state, op))
        .or_else(|| spec_knowledge_index_assign(state, op))
        .or_else(|| spec_knowledge_watch_refresh(state, op))
        .or_else(|| spec_reports(state, op))
        .or_else(|| spec_terminal_acquire(state, op))
        .or_else(|| spec_terminal_input(state, op))
        .or_else(|| spec_terminal_resize_release(state, op))
        .or_else(|| spec_terminals_process(state, op))
        .or_else(|| spec_connectors(state, op))
        .or_else(|| spec_providers(state, op))
        .or_else(|| spec_policy_and_settings(state, op))
        .or_else(|| spec_secrets_specs(state, op))
        .or_else(|| spec_action_approval_spec(state, op))
        .or_else(|| spec_action_reconcile_outcome(state, op))
        .or_else(|| spec_authority_subjects(state, op))
        .or_else(|| spec_declassification(state, op))
        .or_else(|| spec_backups(state, op))
        .or_else(|| spec_admin_ops(state, op))
}

fn spec_projects(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let proj_rev = ctx_project_rev(state, pid);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::CreateProject => {
            let new_pid = ProjectId::from_uuid(fresh);
            CommandSpec {
                summary: "Créer un nouveau projet avec nom et poids d'ordonnancement (1..=10)",
                project_id: Some(new_pid),
                aggregate_id: new_pid.as_uuid(),
                expected_revision: Revision::INITIAL,
                requires_confirmation: false,
                fields: vec![
                    txt(
                        "name",
                        "Nom du projet",
                        "Nouveau projet",
                        true,
                        "Obligatoire non vide",
                    ),
                    int_f(
                        "weight",
                        "Poids (1..10)",
                        5,
                        1,
                        10,
                        true,
                        "Priorité relative du projet",
                    ),
                ],
            }
        }
        OperationName::ReviseProject => {
            let meta = pid.and_then(|p| state.spaces.overview.project_details.get(&p));
            let name = pid
                .and_then(|id| {
                    state
                        .spaces
                        .overview
                        .projects
                        .iter()
                        .find(|p| p.project_id == id)
                })
                .map_or("", |p| p.name.as_str());
            let description = meta.map_or("", |m| m.description.as_str());
            let weight = meta.map_or(5, |m| m.weight);
            let root = meta
                .and_then(|m| m.primary_root_path.as_deref())
                .unwrap_or("");
            CommandSpec {
                summary: "Réviser nom, description et poids du projet sélectionné",
                project_id: pid,
                aggregate_id: pid.map_or_else(Uuid::nil, |id| id.as_uuid()),
                expected_revision: proj_rev,
                requires_confirmation: false,
                fields: vec![
                    txt("name", "Nom du projet", name, true, "Nom mis à jour"),
                    txt(
                        "description",
                        "Description",
                        description,
                        false,
                        "Texte descriptif",
                    ),
                    int_f(
                        "weight",
                        "Poids (1..10)",
                        weight,
                        1,
                        10,
                        true,
                        "Entier 1..=10",
                    ),
                    txt(
                        "adopt_workspace_path",
                        "Ajouter un espace local",
                        "",
                        false,
                        "Chemin absolu à déclarer et adopter explicitement",
                    ),
                    txt(
                        "primary_root_path",
                        "Racine principale",
                        root,
                        false,
                        "Chemin absolu optionnel",
                    ),
                ],
            }
        }
        _ => return None,
    })
}

fn spec_goal_create(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::CreateGoal {
        return None;
    }
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();
    Some(CommandSpec {
        summary: "Créer un goal rattaché au projet actif",
        project_id: pid,
        aggregate_id: fresh,
        expected_revision: Revision::INITIAL,
        requires_confirmation: false,
        fields: vec![
            txt(
                "title",
                "Titre du goal",
                "Objectif principal V1",
                true,
                "Mandat non vide",
            ),
            enum_f(
                "completion_policy",
                "Politique clôture",
                "mechanical",
                &["mechanical", "human", "owner_agent"],
                "Condition de fin",
            ),
            txt(
                "definition_ref",
                "Référence définition",
                "goal.v1",
                true,
                "Ex. goal.v1",
            ),
            csv_f(
                "criteria",
                "Critères de fin",
                "Preuves vérifiées",
                false,
                "Séparés par virgules",
            ),
            int_f(
                "priority",
                "Priorité (1..10)",
                5,
                1,
                10,
                true,
                "Entier 1..=10",
            ),
        ],
    })
}

fn spec_goal_revise(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::ReviseGoal {
        return None;
    }
    let goal = state
        .spaces
        .overview_meta
        .goals
        .get(state.spaces.overview_meta.selected_goal);
    let pid = goal
        .and_then(|g| g.project_id)
        .or_else(|| opt_project(state));
    let gid = goal.and_then(|g| g.goal_id.parse::<Uuid>().ok());
    let rev = goal.map_or(Revision::new(1), |g| g.revision);
    let def_ref = goal
        .and_then(|g| state.spaces.overview_meta.goal_definitions.get(&g.goal_id))
        .map_or("", String::as_str);
    let policy = goal.map_or("mechanical", |g| g.completion_policy.as_str());
    Some(CommandSpec {
        summary: "Réviser le goal sélectionné sans affecter les runs engagés",
        project_id: pid,
        aggregate_id: gid.unwrap_or_else(Uuid::nil),
        expected_revision: rev,
        requires_confirmation: false,
        fields: vec![
            uuid_f(
                "goal_id",
                "ID du goal",
                &opt_uuid_str(gid),
                true,
                "UUID du goal cible",
            ),
            txt(
                "definition_ref",
                "Réf définition",
                def_ref,
                false,
                "Référence non vide (optionnelle)",
            ),
            enum_f(
                "completion_policy",
                "Politique clôture",
                policy,
                &["mechanical", "human", "owner_agent"],
                "Politique cible",
            ),
            txt(
                "reason",
                "Motif",
                "Révision opérateur TUI",
                true,
                "Justification",
            ),
        ],
    })
}

fn spec_goal_decision(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::RecordGoalDecision {
        return None;
    }
    let pid = opt_project(state);
    let goal = state
        .spaces
        .overview_meta
        .goals
        .get(state.spaces.overview_meta.selected_goal);
    let gid = goal.and_then(|g| g.goal_id.parse::<Uuid>().ok());
    let rev = goal.map_or(Revision::new(1), |g| g.revision);
    Some(CommandSpec {
        summary: "Enregistrer une décision humaine explicite sur un goal",
        project_id: pid,
        aggregate_id: gid.unwrap_or_else(Uuid::nil),
        expected_revision: rev,
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "subject_id",
                "ID du goal",
                &opt_uuid_str(gid),
                true,
                "UUID du goal",
            ),
            enum_f(
                "verdict",
                "Verdict",
                "accept",
                &["accept", "rework", "escalate", "fail", "approved"],
                "Décision typée",
            ),
            int_f(
                "criteria_revision",
                "Rév critères",
                1,
                1,
                999_999,
                true,
                "Révision critères",
            ),
            int_f(
                "reviewed_revision",
                "Rév revue",
                1,
                1,
                999_999,
                true,
                "Révision examinée",
            ),
            bool_f(
                "confirmed_explicitly",
                "Confirmation explicite",
                true,
                "true requis",
            ),
            txt(
                "reason",
                "Motif",
                "Décision humaine TUI",
                true,
                "Justification",
            ),
        ],
    })
}

fn spec_mission_assign_or_state(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let mission = opt_mission(state);
    let mission_id = mission.map(|(id, _)| id);
    let mission_rev = mission.map_or(Revision::new(1), |(_, r)| r);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::AssignMission => CommandSpec {
            summary: "Affecter une nouvelle mission sur le projet actif",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                enum_f(
                    "completion_policy",
                    "Politique clôture",
                    "mechanical",
                    &["mechanical", "human", "owner_agent"],
                    "Politique de clôture",
                ),
                enum_f(
                    "state",
                    "État initial",
                    "active",
                    &["active", "ready"],
                    "État initial",
                ),
                uuid_f(
                    "goal_id",
                    "ID du goal lié",
                    "",
                    false,
                    "UUID optionnel du goal",
                ),
            ],
        },
        OperationName::PauseMission
        | OperationName::ResumeMission
        | OperationName::CancelMission => CommandSpec {
            summary: "Demander une transition d'état sur la mission sélectionnée",
            project_id: pid,
            aggregate_id: mission_id.unwrap_or_else(Uuid::nil),
            expected_revision: mission_rev,
            requires_confirmation: op == OperationName::CancelMission,
            fields: vec![
                uuid_f(
                    "mission_id",
                    "ID mission",
                    &opt_uuid_str(mission_id),
                    true,
                    "UUID mission",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Transition demandée par l'opérateur",
                    false,
                    "Motif optionnel",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_mission_revise(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::ReviseMission {
        return None;
    }
    let pid = opt_project(state);
    let mission = opt_mission(state);
    let mission_id = mission.map(|(id, _)| id);
    let mission_rev = mission.map_or(Revision::new(1), |(_, r)| r);
    Some(CommandSpec {
        summary: "Réviser le mandat ou la politique de la mission sélectionnée",
        project_id: pid,
        aggregate_id: mission_id.unwrap_or_else(Uuid::nil),
        expected_revision: mission_rev,
        requires_confirmation: false,
        fields: vec![
            uuid_f(
                "mission_id",
                "ID mission",
                &opt_uuid_str(mission_id),
                true,
                "UUID mission",
            ),
            uuid_f(
                "leader_agent_id",
                "Agent leader",
                "",
                false,
                "UUID agent leader optionnel",
            ),
            enum_f(
                "completion_policy",
                "Politique clôture",
                "mechanical",
                &["mechanical", "human", "owner_agent"],
                "Politique",
            ),
            txt(
                "reason",
                "Motif",
                "Révision mandat depuis TUI",
                true,
                "Justification",
            ),
        ],
    })
}

fn spec_mission_decision(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::RecordMissionDecision {
        return None;
    }
    let pid = opt_project(state);
    let mission = opt_mission(state);
    let mission_id = mission.map(|(id, _)| id);
    let mission_rev = mission.map_or(Revision::new(1), |(_, r)| r);
    Some(CommandSpec {
        summary: "Enregistrer une décision explicite sur la mission sélectionnée",
        project_id: pid,
        aggregate_id: mission_id.unwrap_or_else(Uuid::nil),
        expected_revision: mission_rev,
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "subject_id",
                "ID mission",
                &opt_uuid_str(mission_id),
                true,
                "UUID mission",
            ),
            enum_f(
                "verdict",
                "Verdict",
                "accept",
                &["accept", "rework", "escalate", "fail", "approved"],
                "Verdict",
            ),
            int_f(
                "criteria_revision",
                "Rév critères",
                1,
                1,
                999_999,
                true,
                "Révision critères",
            ),
            int_f(
                "reviewed_revision",
                "Rév revue",
                1,
                1,
                999_999,
                true,
                "Révision examinée",
            ),
            bool_f(
                "confirmed_explicitly",
                "Confirmation explicite",
                true,
                "true requis",
            ),
            txt(
                "reason",
                "Motif",
                "Décision mission TUI",
                true,
                "Justification",
            ),
        ],
    })
}

fn spec_guided_setup_create(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::CreateGuidedSetupDraft {
        return None;
    }
    let fresh = crate::backend::fresh_uuid();
    let tpl = state
        .spaces
        .overview_meta
        .templates
        .get(state.spaces.overview_meta.selected_template);
    let tid = tpl.map_or("template.reconcile-csv", |t| t.id.as_str());
    let title = tpl.map_or("Rapprocher deux CSV", |t| t.title.as_str());
    let policy = tpl.map_or("forbidden", |t| t.model_policy.as_str());
    Some(CommandSpec {
        summary: "Créer un brouillon de démarrage guidé Q-20",
        project_id: state.spaces.overview.selected_project,
        aggregate_id: fresh,
        expected_revision: Revision::INITIAL,
        requires_confirmation: false,
        fields: vec![
            txt(
                "template_id",
                "Template Q-20",
                tid,
                true,
                "Ex. template.reconcile-csv",
            ),
            txt("name", "Nom", title, true, "Libellé du brouillon"),
            txt("goal", "Objectif", title, true, "Objectif non vide requis"),
            csv_f(
                "completion_criteria",
                "Critères de fin",
                "Preuves enregistrées",
                true,
                "Séparés par virgules",
            ),
            enum_f(
                "model_policy",
                "Politique modèle",
                policy,
                &["forbidden", "allowed_bounded"],
                "forbidden = Replay",
            ),
        ],
    })
}

pub(super) fn guided_draft_content_fields(
    draft: Option<&GuidedSetupDraftState>,
) -> Vec<CommandFormField> {
    let params_val = draft
        .and_then(|d| d.parameters.as_ref())
        .map_or_else(String::new, |p| {
            serde_json::to_string(&Value::Object(p.clone())).unwrap_or_default()
        });
    let budget_val = draft
        .and_then(|d| d.budget_micros)
        .map_or_else(String::new, |b| b.to_string());
    let criteria_val = draft
        .filter(|d| !d.completion_criteria.is_empty())
        .map_or_else(
            || String::from("Preuves enregistrées"),
            |d| d.completion_criteria.join(", "),
        );
    let sources_val = draft.map_or_else(String::new, |d| d.sources.join(", "));
    let policies_val = draft.map_or_else(String::new, |d| d.policy_refs.join(", "));
    vec![
        txt(
            "name",
            "Nom du brouillon",
            draft.map_or("Rapprocher deux CSV", |d| d.name.as_str()),
            true,
            "Libellé lisible",
        ),
        txt(
            "goal",
            "Objectif (goal)",
            draft.map_or("Rapprocher deux CSV", |d| d.goal.as_str()),
            true,
            "Obligatoire pour ValidateGuidedSetup",
        ),
        csv_f(
            "completion_criteria",
            "Critères de fin",
            &criteria_val,
            true,
            "Séparés par des virgules",
        ),
        csv_f(
            "sources",
            "Sources déclarées",
            &sources_val,
            false,
            "Chemins/connecteurs séparés par virgules",
        ),
        enum_f(
            "model_policy",
            "Politique modèle",
            draft.map_or("forbidden", |d| d.model_policy.as_str()),
            &["forbidden", "allowed_bounded"],
            "forbidden = Replay sans appel modèle",
        ),
        json_f(
            "parameters",
            "Paramètres (JSON)",
            &params_val,
            false,
            "Objet JSON {} (vide = aucun)",
        ),
        txt(
            "provider_profile_ref",
            "Profil fournisseur",
            draft
                .and_then(|d| d.provider_profile_ref.as_deref())
                .unwrap_or(""),
            false,
            "Référence profil si modèle autorisé",
        ),
        opt_int_f(
            "budget_micros",
            "Budget (micro-USD)",
            &budget_val,
            0,
            i64::MAX,
            "Plafond micro-USD >= 0 ou vide",
        ),
        csv_f(
            "policy_refs",
            "Politiques (policy_refs)",
            &policies_val,
            false,
            "Références séparées par des virgules",
        ),
    ]
}

fn spec_guided_setup_save(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::SaveGuidedSetupDraft {
        return None;
    }
    let draft = state.spaces.overview_meta.guided_draft.as_ref();
    let did = draft.and_then(|d| d.draft_id);
    let rev = draft.map_or(Revision::new(1), |d| d.expected_revision);
    let mut fields = vec![uuid_f(
        "draft_id",
        "ID brouillon",
        &opt_uuid_str(did),
        true,
        "UUID du brouillon",
    )];
    fields.extend(guided_draft_content_fields(draft));
    Some(CommandSpec {
        summary: "Enregistrer une révision du brouillon guidé (invalide validation/aperçu)",
        project_id: draft
            .and_then(|d| d.project_id)
            .or_else(|| opt_project(state)),
        aggregate_id: did.unwrap_or_else(Uuid::nil),
        expected_revision: rev,
        requires_confirmation: false,
        fields,
    })
}

fn spec_guided_setup_verify_apply(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    match op {
        OperationName::ValidateGuidedSetup => Some(spec_guided_setup_validate(state)),
        OperationName::ApplyGuidedSetup => Some(spec_guided_setup_apply(state)),
        _ => None,
    }
}

fn spec_guided_setup_validate(state: &TuiState) -> CommandSpec {
    let draft = state.spaces.overview_meta.guided_draft.as_ref();
    let did = draft.and_then(|d| d.draft_id);
    let rev = draft.map_or(Revision::new(1), |d| d.expected_revision);
    CommandSpec {
        summary: "Valider le brouillon guidé pour produire validation_id",
        project_id: draft
            .and_then(|d| d.project_id)
            .or_else(|| opt_project(state)),
        aggregate_id: did.unwrap_or_else(Uuid::nil),
        expected_revision: rev,
        requires_confirmation: false,
        fields: vec![
            uuid_f(
                "draft_id",
                "ID brouillon",
                &opt_uuid_str(did),
                true,
                "UUID du brouillon",
            ),
            txt(
                "template_id",
                "Template Q-20",
                draft.map_or("template.reconcile-csv", |d| d.template_id.as_str()),
                true,
                "Template attendu",
            ),
        ],
    }
}

fn spec_guided_setup_apply(state: &TuiState) -> CommandSpec {
    let draft = state.spaces.overview_meta.guided_draft.as_ref();
    let did_opt = draft.and_then(|d| d.draft_id);
    let did_str = did_opt.map_or_else(String::new, |d| d.to_string());
    let did = did_opt.unwrap_or_else(Uuid::nil);
    let rev = draft.map_or(Revision::INITIAL, |d| d.expected_revision);
    let vid = draft.and_then(|d| d.validation_id.as_deref()).unwrap_or("");
    let prev = draft
        .and_then(|d| d.preview_digest.as_deref())
        .unwrap_or("");
    let ch = draft.and_then(|d| d.content_hash.as_deref()).unwrap_or("");
    CommandSpec {
        summary: "Appliquer le brouillon validé et prévisualisé sans StartRun",
        project_id: draft
            .and_then(|d| d.project_id)
            .or_else(|| opt_project(state)),
        aggregate_id: did,
        expected_revision: rev,
        requires_confirmation: true,
        fields: vec![
            uuid_f("draft_id", "ID brouillon", &did_str, true, "UUID brouillon"),
            int_f(
                "draft_revision",
                "Révision brouillon",
                i64::try_from(rev.as_u64()).unwrap_or(0),
                0,
                999_999,
                true,
                "Révision exacte du brouillon validé",
            ),
            sha_f(
                "content_hash",
                "Empreinte contenu",
                ch,
                false,
                "sha256:... optionnel",
            ),
            txt(
                "template_id",
                "Template Q-20",
                draft.map_or("template.reconcile-csv", |d| d.template_id.as_str()),
                true,
                "Template",
            ),
            uuid_f(
                "validation_id",
                "validation_id",
                vid,
                true,
                "Obtenu via ValidateGuidedSetup + GetGuidedSetupValidation",
            ),
            sha_f(
                "preview_digest",
                "preview_digest",
                prev,
                true,
                "Obtenu via GetSetupPreview",
            ),
            enum_f(
                "model_policy",
                "Politique modèle",
                draft.map_or("forbidden", |d| d.model_policy.as_str()),
                &["forbidden", "allowed_bounded"],
                "Politique modèle",
            ),
        ],
    }
}

fn spec_prepare_integration(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::PrepareIntegration {
        return None;
    }
    let pid = opt_project(state);
    let mission_id = opt_mission(state).map(|(id, _)| id);
    let run_id = opt_run(state).map(|(id, _)| id);
    let repo_id = ctx_repo_id(state);
    let fresh = crate::backend::fresh_uuid();
    let target_ref = state
        .spaces
        .workspaces
        .integration
        .as_ref()
        .and_then(|i| i.managed_target_branch.clone())
        .unwrap_or_else(|| String::from("refs/heads/unleash-integration"));
    Some(CommandSpec {
        summary: "Préparer un candidat d'intégration Git sans checkout implicite",
        project_id: pid,
        aggregate_id: fresh,
        expected_revision: Revision::INITIAL,
        requires_confirmation: true,
        fields: vec![
            txt("repo_id", "ID dépôt", &repo_id, true, "Dépôt enregistré"),
            uuid_f(
                "mission_id",
                "Mission",
                &opt_uuid_str(mission_id),
                true,
                "UUID mission",
            ),
            uuid_f(
                "workflow_run_id",
                "Run",
                &opt_uuid_str(run_id),
                true,
                "UUID run",
            ),
            oid_f(
                "source_oid",
                "OID source",
                "",
                true,
                "40 ou 64 hex Git (non nul)",
            ),
            txt(
                "target_ref",
                "Ref cible",
                &target_ref,
                true,
                "refs/heads/...",
            ),
            oid_f(
                "expected_target_oid",
                "OID cible attendu",
                "",
                true,
                "40 ou 64 hex Git (non nul)",
            ),
            enum_f(
                "strategy",
                "Stratégie",
                "ff_only",
                &["ff_only", "merge_commit_or_ff", "rebase_then_ff"],
                "Stratégie Git",
            ),
        ],
    })
}

fn spec_workspace_publish_and_retire(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    match op {
        OperationName::PublishIntegration => Some(spec_publish_integration(state, pid)),
        OperationName::RetireWorktree => Some(spec_retire_worktree(state, pid)),
        _ => None,
    }
}

fn spec_publish_integration(state: &TuiState, pid: Option<ProjectId>) -> CommandSpec {
    let repo_id = ctx_repo_id(state);
    let integ_id = state
        .spaces
        .workspaces
        .integration
        .as_ref()
        .and_then(|i| i.integration_id.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let target_ref = state
        .spaces
        .workspaces
        .integration
        .as_ref()
        .and_then(|i| i.managed_target_branch.clone())
        .unwrap_or_else(|| String::from("refs/heads/unleash-integration"));
    CommandSpec {
        summary: "Publier l'intégration préparée vers la référence cible",
        project_id: pid,
        aggregate_id: integ_id.unwrap_or_else(Uuid::nil),
        expected_revision: Revision::new(1),
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "candidate_id",
                "ID candidat",
                &opt_uuid_str(integ_id),
                true,
                "UUID candidat d'intégration",
            ),
            txt(
                "target_ref",
                "Ref cible",
                &target_ref,
                true,
                "refs/heads/...",
            ),
            txt("repo_id", "ID dépôt", &repo_id, false, "Dépôt"),
            txt(
                "reason",
                "Motif",
                "Publication TUI",
                false,
                "Motif optionnel",
            ),
        ],
    }
}

fn spec_retire_worktree(state: &TuiState, pid: Option<ProjectId>) -> CommandSpec {
    let wt = state
        .spaces
        .workspaces
        .worktrees
        .get(state.spaces.workspaces.selected_worktree);
    let wt_uuid = wt
        .and_then(|w| w.worktree_id.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let wid_str = opt_uuid_str(wt_uuid);
    CommandSpec {
        summary: "Retirer proprement un worktree Git géré",
        project_id: pid,
        aggregate_id: wt_uuid.unwrap_or_else(Uuid::nil),
        expected_revision: wt.map_or(Revision::new(1), |w| w.revision),
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "worktree_id",
                "ID worktree",
                &wid_str,
                true,
                "UUID du worktree",
            ),
            txt(
                "path",
                "Chemin",
                wt.map_or("", |w| w.path.as_str()),
                false,
                "Chemin local",
            ),
            enum_f(
                "retention_policy",
                "Rétention branche",
                "keep_branch",
                &["keep_branch", "archive", "delete_if_merged"],
                "Politique",
            ),
            txt(
                "reason",
                "Motif",
                "Retrait demandé depuis TUI",
                false,
                "Justification",
            ),
        ],
    }
}

fn spec_workspace_dependency(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::RequestDependency {
        return None;
    }
    let pid = opt_project(state);
    let producer = opt_mission(state).map(|(id, _)| id);
    let consumer = opt_distinct_consumer_mission(state, producer);
    let fresh = crate::backend::fresh_uuid();
    Some(CommandSpec {
        summary: "Déclarer une dépendance inter-missions producteur -> consommateur",
        project_id: pid,
        aggregate_id: fresh,
        expected_revision: Revision::INITIAL,
        requires_confirmation: false,
        fields: vec![
            uuid_f(
                "producer_mission_id",
                "Mission productrice",
                &opt_uuid_str(producer),
                true,
                "UUID producteur",
            ),
            uuid_f(
                "consumer_mission_id",
                "Mission consommatrice",
                &opt_uuid_str(consumer),
                true,
                "UUID distinct",
            ),
            txt(
                "expected_resource_ref",
                "Ressource attendue",
                "artifact:build",
                true,
                "Référence livrable",
            ),
        ],
    })
}

fn spec_agent_assign(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let mission = opt_mission(state);
    let mission_id = mission.map(|(id, _)| id);
    let mission_rev = mission.map_or(Revision::new(1), |(_, r)| r);
    let agent = state
        .spaces
        .agents
        .entries
        .get(state.spaces.agents.selected_agent);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::CreateAgent => {
            let task = state.spaces.agents.ready_task.as_ref();
            let eff_mission = task.map(|t| t.mission_id.as_uuid()).or(mission_id);
            CommandSpec {
                summary: "Créer un agent logique et sa session durable sur une tâche prête",
                project_id: pid,
                aggregate_id: fresh,
                expected_revision: Revision::INITIAL,
                requires_confirmation: false,
                fields: agent_creation_fields(state, eff_mission, mission_rev),
            }
        }
        OperationName::AssignTask => {
            let aid = agent.and_then(|a| a.agent_id.parse::<Uuid>().ok());
            let tid_opt = state
                .spaces
                .agents
                .ready_task
                .as_ref()
                .map(|t| t.task_id)
                .filter(|u| !u.is_nil());
            CommandSpec {
                summary: "Affecter une tâche prête à un agent logique",
                project_id: pid,
                aggregate_id: tid_opt.unwrap_or_else(Uuid::nil),
                expected_revision: Revision::new(1),
                requires_confirmation: false,
                fields: vec![
                    uuid_f(
                        "task_id",
                        "ID tâche",
                        &opt_uuid_str(tid_opt),
                        true,
                        "UUID de la tâche prête",
                    ),
                    uuid_f(
                        "agent_id",
                        "ID agent",
                        &opt_uuid_str(aid),
                        true,
                        "UUID de l'agent",
                    ),
                ],
            }
        }
        _ => return None,
    })
}

fn agent_creation_fields(
    state: &TuiState,
    eff_mission: Option<Uuid>,
    mission_rev: Revision,
) -> Vec<CommandFormField> {
    let task = state.spaces.agents.ready_task.as_ref();
    let mut fields = agent_operator_fields(state);
    fields.extend([
        uuid_f(
            "mission_id",
            "Mission",
            &opt_uuid_str(eff_mission),
            true,
            "UUID mission (agent de tâche)",
        ),
        int_f(
            "mission_revision",
            "Rév mission",
            i64::try_from(task.map_or(mission_rev.as_u64(), |t| t.mission_revision.as_u64()))
                .unwrap_or(1),
            1,
            999_999,
            true,
            "Révision mission",
        ),
        uuid_f(
            "task_id",
            "ID tâche",
            &opt_uuid_str(task.map(|t| t.task_id)),
            true,
            "UUID tâche prête (agent de tâche)",
        ),
        int_f(
            "task_revision",
            "Rév tâche",
            i64::try_from(task.map_or(1, |t| t.task_revision.as_u64())).unwrap_or(1),
            1,
            999_999,
            true,
            "Révision tâche",
        ),
    ]);
    fields
}

fn agent_operator_fields(state: &TuiState) -> Vec<CommandFormField> {
    let agent = state
        .spaces
        .agents
        .entries
        .get(state.spaces.agents.selected_agent);
    vec![
        enum_f(
            "mode",
            "Création",
            "task_worker",
            &[
                "task_worker",
                "bootstrap_project_leader",
                "operator_delegation",
            ],
            "Agent de tâche ou premier pilote du projet",
        ),
        enum_f(
            "level",
            "Niveau délégué",
            "N",
            &["N", "N+1", "N+2"],
            "Niveau du rôle publié",
        ),
        uuid_f(
            "organization_parent_id",
            "Agent parent",
            &opt_uuid_str(agent.and_then(|a| a.agent_id.parse::<Uuid>().ok())),
            false,
            "UUID d’un pilote actif",
        ),
        uuid_f(
            "owner_agent_id",
            "Agent responsable",
            &opt_uuid_str(agent.and_then(|a| a.agent_id.parse::<Uuid>().ok())),
            false,
            "UUID du responsable dans la hiérarchie",
        ),
        txt(
            "scope_ref",
            "Portée de mission",
            "",
            false,
            "Référence de portée explicite et retenue",
        ),
        uuid_f(
            "role_binding_ref",
            "Rôle publié N+2",
            "",
            false,
            "UUID public de SearchRoles",
        ),
        txt(
            "objective",
            "Objectif du pilote",
            "",
            false,
            "Objectif explicite du projet",
        ),
    ]
}

fn spec_agent_control(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let agent = state
        .spaces
        .agents
        .entries
        .get(state.spaces.agents.selected_agent);

    Some(match op {
        OperationName::RequestInterruption => {
            let inv_id = state
                .spaces
                .agents
                .invocations
                .get(state.spaces.agents.selected_invocation)
                .and_then(|i| i.invocation_id.parse::<Uuid>().ok());
            CommandSpec {
                summary: "Demander l'interruption coopérative de l'invocation sélectionnée",
                project_id: pid,
                aggregate_id: inv_id.unwrap_or_else(Uuid::nil),
                expected_revision: Revision::new(1),
                requires_confirmation: true,
                fields: vec![
                    enum_f(
                        "target_kind",
                        "Type cible",
                        "invocation",
                        &["invocation", "attempt", "mission"],
                        "Cible",
                    ),
                    uuid_f(
                        "invocation_id",
                        "ID cible",
                        &opt_uuid_str(inv_id),
                        true,
                        "UUID cible",
                    ),
                    txt(
                        "reason",
                        "Motif",
                        "Interruption demandée par l'opérateur",
                        true,
                        "Justification",
                    ),
                ],
            }
        }
        OperationName::RequestAgentReassignment => {
            let aid = agent.and_then(|a| a.agent_id.parse::<Uuid>().ok());
            CommandSpec {
                summary: "Réaffecter l'agent au prochain point sûr",
                project_id: pid,
                aggregate_id: aid.unwrap_or_else(Uuid::nil),
                expected_revision: agent.map_or(Revision::new(1), |a| a.revision),
                requires_confirmation: true,
                fields: vec![
                    uuid_f(
                        "agent_id",
                        "ID agent",
                        &opt_uuid_str(aid),
                        true,
                        "UUID agent",
                    ),
                    txt(
                        "reason",
                        "Motif",
                        "Réaffectation manuelle TUI",
                        true,
                        "Justification",
                    ),
                ],
            }
        }
        _ => return None,
    })
}

fn spec_conversations(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let agent = state
        .spaces
        .agents
        .entries
        .get(state.spaces.agents.selected_agent);
    let conv = state
        .spaces
        .conversations
        .threads
        .get(state.spaces.conversations.selected_thread);

    Some(match op {
        OperationName::SendHumanMessage => {
            let cid = conv.map_or("", |c| c.thread_id.as_str());
            let agg = cid.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil());
            let draft_body = if state.spaces.conversations.draft_message.trim().is_empty() {
                "Point d'étape opérateur depuis TUI"
            } else {
                state.spaces.conversations.draft_message.trim()
            };
            let profile = assistant_profile_suggestion(state);
            CommandSpec {
                summary: "Envoyer un message, avec réponse IA si un profil exact est choisi",
                project_id: pid,
                aggregate_id: agg,
                expected_revision: conv.map_or(Revision::new(1), |c| c.revision),
                requires_confirmation: false,
                fields: assistant_message_fields(cid, draft_body, profile),
            }
        }
        OperationName::RequestContextCompaction => {
            let sid = agent
                .and_then(|a| a.session_id.as_deref())
                .and_then(|s| s.parse::<Uuid>().ok())
                .filter(|u| !u.is_nil());
            CommandSpec {
                summary: "Demander une compaction explicite du manifeste de contexte",
                project_id: pid,
                aggregate_id: sid.unwrap_or_else(Uuid::nil),
                expected_revision: agent.map_or(Revision::new(1), |a| a.revision),
                requires_confirmation: false,
                fields: vec![
                    uuid_f(
                        "session_id",
                        "ID session",
                        &opt_uuid_str(sid),
                        true,
                        "UUID session durable",
                    ),
                    enum_f(
                        "reason",
                        "Motif",
                        "operator_request",
                        &["operator_request", "token_pressure"],
                        "Motif",
                    ),
                ],
            }
        }
        _ => return None,
    })
}

pub(super) fn assistant_profile_suggestion(state: &TuiState) -> Option<(&str, u64)> {
    let settings = &state.spaces.settings;
    if let Some((id, version)) = settings.chat_profile_selection.as_ref() {
        return Some((id.as_str(), *version));
    }
    if !settings.chat_default_profile_read {
        return None;
    }
    let preference = settings
        .chat_default_profile
        .as_ref()
        .or(settings.chat_user_default_profile.as_ref())?;
    let id = preference.get("profile_id")?.as_str()?;
    let version = preference
        .get("profile_version")?
        .as_u64()
        .filter(|v| (1..=9_007_199_254_740_991).contains(v))?;
    id.parse::<Uuid>().ok().filter(|id| !id.is_nil())?;
    Some((id, version))
}

fn assistant_message_fields(
    cid: &str,
    draft_body: &str,
    profile: Option<(&str, u64)>,
) -> Vec<CommandFormField> {
    vec![
        uuid_f("conversation_id", "ID conversation", cid, true, "Fil cible"),
        txt(
            "body",
            "Message",
            draft_body,
            true,
            "Contenu texte non vide",
        ),
        uuid_f(
            "profile_id",
            "Profil IA (vide : message humain)",
            profile.map_or("", |(id, _)| id),
            false,
            "Profil exact, autorisation vérifiée par le daemon",
        ),
        int_f(
            "profile_version",
            "Version du profil",
            profile.map_or(1, |(_, version)| i64::try_from(version).unwrap_or(1)),
            1,
            9_007_199_254_740_991,
            true,
            "Version immuable choisie",
        ),
        enum_f(
            "model_policy",
            "Politique modèle",
            "allowed_bounded",
            &["allowed_bounded", "forbidden"],
            "forbidden interdit tout appel modèle",
        ),
        int_f(
            "max_output_tokens",
            "Jetons maximum",
            512,
            1,
            4096,
            true,
            "De 1 à 4096 jetons, dans la borne du profil",
        ),
        int_f(
            "timeout_ms",
            "Délai maximum (ms)",
            60_000,
            1,
            60_000,
            true,
            "De 1 à 60 000 ms, attente et exécution comprises",
        ),
        csv_f(
            "citations",
            "Citations",
            "",
            false,
            "evidence:... / report:...",
        ),
    ]
}

fn spec_workflow_draft_edit(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let wf = &state.spaces.automations.workflow_draft;
    let draft_uuid = wf
        .draft_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::CreateWorkflowDraft => CommandSpec {
            summary: "Créer un brouillon de workflow manuel",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![txt(
                "text",
                "Source workflow",
                &wf.draft_text,
                false,
                "YAML/JSON workflow",
            )],
        },
        OperationName::SaveWorkflowDraft => CommandSpec {
            summary: "Enregistrer le texte courant du brouillon workflow",
            project_id: pid,
            aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
            expected_revision: wf.draft_revision.max(Revision::new(1)),
            requires_confirmation: false,
            fields: vec![txt(
                "text",
                "Texte brouillon",
                &wf.draft_text,
                false,
                "Contenu conservé tel quel",
            )],
        },
        OperationName::DraftWorkflowFromIntent => CommandSpec {
            summary: "Générer un brouillon workflow depuis une intention textuelle",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "intent_text",
                    "Intention",
                    "Automatiser le contrôle quotidien",
                    true,
                    "Description non vide",
                ),
                txt(
                    "target_workflow_id",
                    "ID workflow cible",
                    &wf.workflow_id,
                    false,
                    "Identifiant logique",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_workflow_draft_verify(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let wf = &state.spaces.automations.workflow_draft;
    let draft_uuid = wf
        .draft_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let rev_num = i64::try_from(wf.draft_revision.as_u64().max(1)).unwrap_or(1);

    Some(match op {
        OperationName::ValidateWorkflowDraft | OperationName::NormalizeWorkflowDraft => {
            let summary = if op == OperationName::ValidateWorkflowDraft {
                "Valider syntaxe et contrats du brouillon workflow sans créer de run"
            } else {
                "Normaliser l'AST du brouillon workflow"
            };
            CommandSpec {
                summary,
                project_id: pid,
                aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
                expected_revision: wf.draft_revision.max(Revision::new(1)),
                requires_confirmation: false,
                fields: vec![
                    uuid_f(
                        "draft_id",
                        "ID brouillon",
                        &opt_uuid_str(draft_uuid),
                        true,
                        "UUID brouillon",
                    ),
                    int_f(
                        "draft_revision",
                        "Révision brouillon",
                        rev_num,
                        1,
                        999_999,
                        true,
                        "Révision >= 1",
                    ),
                ],
            }
        }
        OperationName::SimulateWorkflow => CommandSpec {
            summary: "Simuler la trajectoire workflow sans outil réel",
            project_id: pid,
            aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
            expected_revision: wf.draft_revision.max(Revision::new(1)),
            requires_confirmation: false,
            fields: vec![
                uuid_f(
                    "draft_id",
                    "ID brouillon",
                    &opt_uuid_str(draft_uuid),
                    true,
                    "UUID brouillon",
                ),
                txt(
                    "scenario_name",
                    "Scénario",
                    "nominal",
                    false,
                    "Nom du scénario",
                ),
                int_f(
                    "seed",
                    "Graine",
                    42,
                    0,
                    i64::MAX,
                    false,
                    "Graine déterministe",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_workflow_publish(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::PublishWorkflowVersion {
        return None;
    }
    let pid = opt_project(state);
    let wf = &state.spaces.automations.workflow_draft;
    let draft_uuid = wf
        .draft_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let vid = wf.validation_report_id.as_deref().unwrap_or("");
    let dig = wf.normalized_digest.as_deref().unwrap_or("");
    Some(CommandSpec {
        summary: "Publier une version immuable du workflow validé",
        project_id: pid,
        aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
        expected_revision: wf.draft_revision.max(Revision::new(1)),
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "draft_id",
                "ID brouillon",
                &opt_uuid_str(draft_uuid),
                true,
                "UUID brouillon",
            ),
            int_f(
                "draft_revision",
                "Rév brouillon",
                i64::try_from(wf.draft_revision.as_u64().max(1)).unwrap_or(1),
                1,
                999_999,
                true,
                "Révision >= 1",
            ),
            uuid_f(
                "validation_report_id",
                "ID validation",
                vid,
                true,
                "Rapport de validation",
            ),
            sha_f(
                "normalized_digest",
                "Digest normalisé",
                dig,
                true,
                "sha256:...",
            ),
            txt(
                "workflow_id",
                "ID workflow",
                &wf.workflow_id,
                true,
                "Minuscules [a-z0-9._-]+",
            ),
            int_f(
                "expected_previous_version",
                "Version préc.",
                0,
                0,
                999_999,
                true,
                "0 initial",
            ),
        ],
    })
}

fn spec_run_lifecycle(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let mission_id = opt_mission(state).map(|(id, _)| id);
    let run = opt_run(state);
    let run_id = run.map(|(id, _)| id);
    let run_rev = run.map_or(Revision::new(1), |(_, r)| r);
    let wf = &state.spaces.automations.workflow_draft;
    let fresh = crate::backend::fresh_uuid();
    let dig = wf.normalized_digest.as_deref().unwrap_or("");

    Some(match op {
        OperationName::CreateRun => CommandSpec {
            summary: "Créer un run opérationnel à partir d'une version publiée (sans StartRun)",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                enum_f(
                    "source_kind",
                    "Source publiée",
                    "workflow_version",
                    &["workflow_version", "automation_version"],
                    "Choix explicite du type de version publiée",
                ),
                uuid_f(
                    "mission_id",
                    "Mission",
                    &opt_uuid_str(mission_id),
                    true,
                    "UUID mission",
                ),
                txt(
                    "workflow_id",
                    "ID source publiée",
                    &wf.workflow_id,
                    true,
                    "Workflow ou automation_version_id exact selon la source",
                ),
                int_f(
                    "version",
                    "Version publiée",
                    1,
                    1,
                    999_999,
                    true,
                    "Numéro de version",
                ),
                sha_f("digest", "Digest version", dig, true, "sha256:..."),
                txt(
                    "data_revision_ref",
                    "Révision CSV (automatisation)",
                    state
                        .spaces
                        .automations
                        .csv_revision_id
                        .as_deref()
                        .unwrap_or(""),
                    false,
                    "Référence immuable requise pour automation_version",
                ),
                enum_f(
                    "automation_mode",
                    "Mode automatisation",
                    "replay",
                    &["replay", "supervised"],
                    "Mode publié ; vérifié par le daemon",
                ),
                txt(
                    "selection_reason",
                    "Motif sélection",
                    "Lancement depuis TUI",
                    true,
                    "Motif",
                ),
                sha_f("scope_ref", "Digest portée", "", true, "sha256:..."),
            ],
        },
        OperationName::StartRun => CommandSpec {
            summary: "Démarrer le run préparé (consomme une place d'admission)",
            project_id: pid,
            aggregate_id: run_id.unwrap_or_else(Uuid::nil),
            expected_revision: run_rev,
            requires_confirmation: true,
            fields: vec![uuid_f(
                "run_id",
                "ID run",
                &opt_uuid_str(run_id),
                true,
                "UUID du run cible",
            )],
        },
        _ => return None,
    })
}

fn spec_run_decisions(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let run = opt_run(state);
    let run_id = run.map(|(id, _)| id);
    let run_rev = run.map_or(Revision::new(1), |(_, r)| r);
    let step_id = state
        .spaces
        .automations
        .dry_run
        .as_ref()
        .and_then(|d| d.step_id.as_deref())
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());

    Some(match op {
        OperationName::AcceptStep => CommandSpec {
            summary: "Accepter explicitement une étape humaine suspendue",
            project_id: pid,
            aggregate_id: step_id.unwrap_or_else(Uuid::nil),
            expected_revision: run_rev,
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "step_id",
                    "ID étape",
                    &opt_uuid_str(step_id),
                    true,
                    "UUID exact step_instances.step_id",
                ),
                uuid_f(
                    "run_id",
                    "ID run",
                    &opt_uuid_str(run_id),
                    false,
                    "UUID du run optionnel",
                ),
                int_f(
                    "step_attempt",
                    "Tentative étape",
                    1,
                    1,
                    999,
                    false,
                    "Numéro de tentative",
                ),
                txt(
                    "reason",
                    "Motif",
                    "AUTOMATION_HUMAN_STEP_REQUIRED",
                    true,
                    "Motif explicite",
                ),
            ],
        },
        OperationName::RequestCorrection => CommandSpec {
            summary: "Demander une correction bornée sur une étape / checkpoint du run",
            project_id: pid,
            aggregate_id: step_id.unwrap_or_else(Uuid::nil),
            expected_revision: run_rev,
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "step_id",
                    "ID étape",
                    &opt_uuid_str(step_id),
                    true,
                    "UUID étape exacte",
                ),
                uuid_f(
                    "run_id",
                    "ID run",
                    &opt_uuid_str(run_id),
                    false,
                    "UUID run optionnel",
                ),
                txt(
                    "instructions",
                    "Instructions",
                    "Vérifier les assertions avant poursuite",
                    true,
                    "Instructions bornées",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Correction demandée depuis TUI",
                    false,
                    "Motif",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_run_controls(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let run = opt_run(state);
    let run_id = run.map(|(id, _)| id);
    let run_rev = run.map_or(Revision::new(1), |(_, r)| r);

    Some(match op {
        OperationName::PauseRun | OperationName::ResumeRun | OperationName::CancelRun => {
            CommandSpec {
                summary: "Contrôler l'exécution du run sélectionné",
                project_id: pid,
                aggregate_id: run_id.unwrap_or_else(Uuid::nil),
                expected_revision: run_rev,
                requires_confirmation: op == OperationName::CancelRun,
                fields: vec![
                    uuid_f(
                        "run_id",
                        "ID run",
                        &opt_uuid_str(run_id),
                        true,
                        "UUID du run",
                    ),
                    txt(
                        "reason",
                        "Motif",
                        "Contrôle opérateur TUI",
                        false,
                        "Justification",
                    ),
                ],
            }
        }
        OperationName::BindRole => CommandSpec {
            summary: "Lier un rôle versionné à un slot du workflow",
            project_id: pid,
            aggregate_id: run_id.unwrap_or_else(Uuid::nil),
            expected_revision: run_rev,
            requires_confirmation: false,
            fields: vec![
                uuid_f("run_id", "ID run", &opt_uuid_str(run_id), true, "UUID run"),
                txt("slot_id", "Slot workflow", "reviewer", true, "Nom du slot"),
                uuid_f(
                    "role_version_id",
                    "ID version rôle",
                    "",
                    false,
                    "UUID registre",
                ),
                txt(
                    "justification",
                    "Justification",
                    "Adéquation vérifiée",
                    false,
                    "Justification",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_automation_draft_edit(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let draft_uuid = state
        .spaces
        .automations
        .workflow_draft
        .draft_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::CreateAutomationDraft => CommandSpec {
            summary: "Créer un brouillon d'automatisation réutilisable",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "entry_id",
                    "ID automatisation",
                    "auto.reconcile.csv",
                    true,
                    "Identifiant logique",
                ),
                enum_f(
                    "origin_kind",
                    "Origine",
                    "manual",
                    &["manual", "learn", "repair", "derived"],
                    "Origine",
                ),
                enum_f(
                    "mode",
                    "Mode",
                    "replay",
                    &["replay", "supervised"],
                    "replay vs supervised",
                ),
                txt(
                    "content",
                    "Contenu",
                    "steps: []",
                    false,
                    "Définition YAML/JSON",
                ),
            ],
        },
        OperationName::SaveAutomationDraft => CommandSpec {
            summary: "Enregistrer les modifications d'un brouillon d'automatisation",
            project_id: pid,
            aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
            expected_revision: Revision::new(1),
            requires_confirmation: false,
            fields: vec![
                txt("content", "Contenu", "steps: []", false, "Contenu complet"),
                txt("reason", "Motif", "Sauvegarde TUI", false, "Motif"),
            ],
        },
        _ => return None,
    })
}

fn spec_automation_draft_eval(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let draft_uuid = state
        .spaces
        .automations
        .workflow_draft
        .draft_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let draft_rev = state
        .spaces
        .automations
        .workflow_draft
        .draft_revision
        .as_u64()
        .max(1);
    match op {
        OperationName::ValidateAutomationDraft => {
            Some(spec_validate_automation_draft(pid, draft_uuid, draft_rev))
        }
        OperationName::EvaluateAutomationDraft => {
            Some(spec_evaluate_automation_draft(pid, draft_uuid, draft_rev))
        }
        _ => None,
    }
}

fn spec_validate_automation_draft(
    pid: Option<ProjectId>,
    draft_uuid: Option<Uuid>,
    draft_rev: u64,
) -> CommandSpec {
    CommandSpec {
        summary: "Valider un brouillon d'automatisation",
        project_id: pid,
        aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
        expected_revision: Revision::new(draft_rev),
        requires_confirmation: false,
        fields: vec![
            uuid_f(
                "draft_id",
                "ID brouillon",
                &opt_uuid_str(draft_uuid),
                true,
                "UUID brouillon",
            ),
            int_f(
                "draft_revision",
                "Révision",
                i64::try_from(draft_rev).unwrap_or(1),
                1,
                999_999,
                true,
                "Révision",
            ),
        ],
    }
}

fn spec_evaluate_automation_draft(
    pid: Option<ProjectId>,
    draft_uuid: Option<Uuid>,
    draft_rev: u64,
) -> CommandSpec {
    CommandSpec {
        summary: "Évaluer un brouillon d'automatisation (dry-run / fixture / live)",
        project_id: pid,
        aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
        expected_revision: Revision::new(draft_rev),
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "draft_id",
                "ID brouillon",
                &opt_uuid_str(draft_uuid),
                true,
                "UUID brouillon",
            ),
            int_f(
                "draft_revision",
                "Révision brouillon",
                i64::try_from(draft_rev).unwrap_or(1),
                1,
                999_999,
                true,
                "Révision attendue",
            ),
            enum_f(
                "automation_mode",
                "Mode exécution",
                "replay",
                &["replay", "supervised"],
                "replay/supervised",
            ),
            txt(
                "template_id",
                "Template",
                "template.reconcile-csv",
                false,
                "Template Q-20",
            ),
            enum_f(
                "target",
                "Cible",
                "fixture",
                &["simulation", "fixture", "test_service", "live"],
                "Catégorie cible",
            ),
            enum_f(
                "model_policy",
                "Politique modèle",
                "forbidden",
                &["forbidden", "allowed_bounded"],
                "Politique",
            ),
        ],
    }
}

fn spec_automation_design_pub(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();
    let draft_uuid = state
        .spaces
        .automations
        .workflow_draft
        .draft_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());

    Some(match op {
        OperationName::LearnAutomation => CommandSpec {
            summary: "Lancer une conception assistée LearnAutomation bornée",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: true,
            fields: vec![
                txt(
                    "target_ref",
                    "Cible conception",
                    "demo.learn.csv",
                    true,
                    "Cible autorisée",
                ),
                enum_f(
                    "model_policy",
                    "Politique modèle",
                    "allowed_bounded",
                    &["forbidden", "allowed_bounded"],
                    "Politique",
                ),
                int_f(
                    "budget_micros",
                    "Budget (µUSD)",
                    2_000_000,
                    0,
                    100_000_000,
                    false,
                    "Plafond micro-dollars",
                ),
            ],
        },
        OperationName::PublishAutomationVersion => CommandSpec {
            summary: "Publier une version immuable d'automatisation",
            project_id: pid,
            aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
            expected_revision: Revision::new(1),
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "draft_id",
                    "ID brouillon",
                    &opt_uuid_str(draft_uuid),
                    true,
                    "UUID brouillon",
                ),
                int_f(
                    "draft_revision",
                    "Rév brouillon",
                    1,
                    1,
                    999_999,
                    true,
                    "Révision",
                ),
                txt(
                    "release_notes",
                    "Notes",
                    "Publication V1 depuis TUI",
                    false,
                    "Notes",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_automation_versions(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::DeprecateAutomationVersion | OperationName::RevokeAutomationVersion => {
            CommandSpec {
                summary: "Déprécier ou révoquer une version d'automatisation publiée",
                project_id: pid,
                aggregate_id: fresh,
                expected_revision: Revision::new(1),
                requires_confirmation: true,
                fields: vec![
                    txt(
                        "automation_version_id",
                        "ID version",
                        "auto.reconcile.csv@1",
                        true,
                        "Version cible",
                    ),
                    txt(
                        "reason",
                        "Motif",
                        "Cycle de vie version TUI",
                        true,
                        "Justification obligatoire",
                    ),
                ],
            }
        }
        OperationName::RepairAutomation => {
            let selected_report_id = state
                .spaces
                .reports
                .reports
                .get(state.spaces.reports.selected)
                .map_or("", |r| r.report_id.as_str());
            CommandSpec {
                summary: "Ouvrir un nouveau brouillon de réparation séparée mandatée",
                project_id: pid,
                aggregate_id: fresh,
                expected_revision: Revision::INITIAL,
                requires_confirmation: true,
                fields: vec![
                    txt(
                        "source_automation_version_id",
                        "Version source",
                        "",
                        true,
                        "Version d'automatisation source obligatoire",
                    ),
                    txt(
                        "source_report_id",
                        "Rapport source",
                        selected_report_id,
                        false,
                        "Rapport d'incident associé (optionnel)",
                    ),
                    txt(
                        "reason",
                        "Motif",
                        "Réparation suite incident observé",
                        true,
                        "Justification",
                    ),
                ],
            }
        }
        _ => return None,
    })
}

fn spec_automation_data(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::ImportAutomationData => CommandSpec {
            summary: "Importer des données CSV/JSON immuables (ou 'C' dans Automations pour réparer CSV)",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "path",
                    "Chemin relatif projet",
                    "data/input.csv",
                    true,
                    "Chemin relatif autorisé",
                ),
                txt("schema_ref", "Schéma validation", "", false, "Optionnel"),
            ],
        },
        OperationName::ValidateAutomationData => CommandSpec {
            summary: "Valider une révision immuable de données contre une automatisation",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::new(1),
            requires_confirmation: false,
            fields: vec![
                txt(
                    "data_revision_id",
                    "ID révision données",
                    "data-rev-1",
                    true,
                    "Révision immuable",
                ),
                txt(
                    "automation_version_id",
                    "Version automatisation",
                    "auto.reconcile.csv@1",
                    true,
                    "Version cible",
                ),
                enum_f(
                    "automation_mode",
                    "Mode",
                    "replay",
                    &["replay", "supervised"],
                    "Mode visé",
                ),
            ],
        },
        _ => return None,
    })
}
