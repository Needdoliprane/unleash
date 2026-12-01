// SPDX-License-Identifier: Apache-2.0
//! Contrat du jeu de données de développement (ADR-23) : identités déterministes, moteurs
//! locaux en boucle, aucun secret. Les attentes sont des littéraux indépendants du jeu.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "Test de contrat sur des littéraux"
)]

use std::collections::HashSet;

use unleash_cli::dev_seed::dataset;
use unleash_domain::DataLocality;
use unleash_protocol::{
    ProviderAuthentication, ProviderKind, ProviderPricing, ProviderServerManagement,
};

const ALPHA: &str = "0de5eed0-0000-4000-8000-000000000001";
const BETA: &str = "0de5eed0-0000-4000-8000-000000000002";
const MISSION_ALPHA: &str = "0de5eed0-0000-4000-8000-000000000003";
const MISSION_BETA: &str = "0de5eed0-0000-4000-8000-000000000004";
const OLLAMA: &str = "0de5eed0-0000-4000-8000-000000000011";
const LMSTUDIO: &str = "0de5eed0-0000-4000-8000-000000000012";
const LLAMACPP: &str = "0de5eed0-0000-4000-8000-000000000013";
const OLLAMA_ALPHA: &str = "0de5eed0-0000-4000-8000-000000000014";
const WORKFLOW_DRAFT_ALPHA: &str = "0de5eed0-0000-4000-8000-000000000021";
const WORKFLOW_VALIDATION_ALPHA: &str = "0de5eed0-0000-4000-8000-000000000022";
const RUN_ALPHA: &str = "0de5eed0-0000-4000-8000-000000000023";

#[test]
fn dev_seed_projects_carry_stable_identities_and_missions() {
    assert_eq!(dataset::ID, "unleash-dev-seed-v1");
    assert_eq!(dataset::STEP_COUNT, 17);
    let projects = dataset::projects();
    assert_eq!(
        (projects[0].id.to_string(), projects[0].name),
        (ALPHA.to_owned(), "devseed-alpha")
    );
    assert_eq!(
        (
            projects[0].description,
            projects[0].weight,
            projects[0].with_repository
        ),
        (
            "Projet de développement avec dépôt Git de fixture.",
            2,
            true
        )
    );
    assert_eq!(
        (
            projects[0].mission.id.to_string(),
            projects[0].mission.completion_policy,
            projects[0].mission.state
        ),
        (MISSION_ALPHA.to_owned(), "mechanical", "active")
    );
    assert_eq!(
        (projects[1].id.to_string(), projects[1].name),
        (BETA.to_owned(), "devseed-beta")
    );
    assert_eq!(
        (
            projects[1].description,
            projects[1].weight,
            projects[1].with_repository
        ),
        ("Projet de développement sans dépôt ni racine.", 1, false)
    );
    assert_eq!(
        (
            projects[1].mission.id.to_string(),
            projects[1].mission.completion_policy,
            projects[1].mission.state
        ),
        (MISSION_BETA.to_owned(), "human", "proposed")
    );
    assert_eq!(
        projects,
        dataset::projects(),
        "le jeu ne dépend d'aucun aléa"
    );
}

#[test]
fn dev_seed_provider_profiles_declare_local_engines_without_any_secret() {
    let profiles = dataset::provider_profiles().unwrap();
    let expected = [
        (
            OLLAMA,
            ProviderKind::Ollama,
            "devseed-ollama",
            None,
            "http://127.0.0.1:11434/",
        ),
        (
            LMSTUDIO,
            ProviderKind::Lmstudio,
            "devseed-lmstudio",
            None,
            "http://127.0.0.1:1234/v1",
        ),
        (
            LLAMACPP,
            ProviderKind::LlamaCpp,
            "devseed-llamacpp",
            None,
            "http://127.0.0.1:8080/v1",
        ),
        (
            OLLAMA_ALPHA,
            ProviderKind::Ollama,
            "devseed-ollama-alpha",
            Some(ALPHA),
            "http://127.0.0.1:11434/",
        ),
    ];
    assert_eq!(profiles.len(), expected.len());
    for (profile, (id, kind, model, scope, endpoint)) in profiles.iter().zip(expected) {
        assert_eq!(profile.profile_id.to_string(), id);
        assert_eq!(
            profile.scope.map(|id| id.to_string()),
            scope.map(str::to_owned)
        );
        let payload = &profile.payload;
        assert_eq!(payload.provider_kind(), kind);
        assert_eq!(payload.model(), model);
        assert_eq!(payload.endpoint(), endpoint);
        assert!(endpoint.starts_with("http://127.0.0.1:"), "{endpoint}");
        assert!(matches!(payload.auth(), ProviderAuthentication::None));
        assert_eq!(payload.locality(), DataLocality::LocalOnly);
        assert_eq!(
            payload.server_management(),
            ProviderServerManagement::UserManaged
        );
        assert!(matches!(payload.pricing(), ProviderPricing::NoneLocal));
        assert_eq!(payload.declared_capabilities(), ["text"].as_slice());
    }
    assert_eq!(
        dataset::provider_profiles().unwrap(),
        profiles,
        "le jeu ne dépend d'aucun aléa"
    );
}

#[test]
fn dev_seed_policies_publish_standard_isolation_and_a_standard_model_policy() {
    let policies = dataset::policies();
    assert_eq!(policies.len(), 2);
    assert_eq!(
        (
            policies[0].scope,
            policies[0].isolation_mode,
            policies[0].policy_version
        ),
        (None, "standard", "devseed-global-1")
    );
    assert_eq!(
        policies[0].reason,
        "Politique standard de la base de développement."
    );
    assert_eq!(
        (
            policies[1].scope,
            policies[1].isolation_mode,
            policies[1].policy_version
        ),
        (Some(dataset::projects()[1].id), "strict", "devseed-beta-1")
    );
    assert_eq!(
        policies[1].reason,
        "Politique stricte du projet de développement."
    );

    let model = dataset::model_policy();
    assert_eq!(model.policy_id, "policy.standard");
    assert_eq!(model.allowed_capabilities, ["text"].as_slice());
    assert_eq!(model.allowed.len(), 3);
    assert_eq!(model.fallback.to_string(), LMSTUDIO);
    assert_eq!(
        (
            model.limits.max_llm_calls,
            model.limits.max_output_tokens,
            model.limits.max_cost_microusd,
            model.limits.max_duration_seconds
        ),
        (1_000, 100_000, 0, 3_600)
    );
}

#[test]
fn dev_seed_command_identities_are_stable_and_pairwise_distinct() {
    assert_eq!(
        dataset::command_id(1).to_string(),
        "0de5eed0-0000-4000-8000-000000001002"
    );
    assert_eq!(
        dataset::request_id(1).to_string(),
        "0de5eed0-0000-4000-8000-000000001003"
    );
    assert_eq!(
        dataset::command_id(dataset::STEP_COUNT).to_string(),
        "0de5eed0-0000-4000-8000-000000001022"
    );
    assert_eq!(
        dataset::request_id(dataset::STEP_COUNT).to_string(),
        "0de5eed0-0000-4000-8000-000000001023"
    );
    let identities: HashSet<String> = (1..=dataset::STEP_COUNT)
        .flat_map(|step| {
            [
                dataset::command_id(step).to_string(),
                dataset::request_id(step).to_string(),
            ]
        })
        .collect();
    assert_eq!(identities.len(), 2 * dataset::STEP_COUNT);
}

#[test]
fn dev_seed_workflow_and_run_carry_stable_identities() {
    let workflow = dataset::workflow_run();
    assert_eq!(workflow.project_id.to_string(), ALPHA);
    assert_eq!(workflow.mission_id.to_string(), MISSION_ALPHA);
    assert_eq!(workflow.draft_id.to_string(), WORKFLOW_DRAFT_ALPHA);
    assert_eq!(
        workflow.validation_report_id.to_string(),
        WORKFLOW_VALIDATION_ALPHA
    );
    assert_eq!(workflow.workflow_id, "devseed.alpha.ready");
    assert_eq!(workflow.version, 1);
    assert_eq!(workflow.run_id.to_string(), RUN_ALPHA);
    let definition = dataset::workflow_definition();
    assert_eq!(definition["schema_version"], "unleash.workflow.v1.1");
    assert_eq!(definition["workflow_id"], "devseed.alpha.ready");
    assert_eq!(definition["version"], 1);
    assert_eq!(definition["model_policy"], "forbidden");
    assert_eq!(workflow, dataset::workflow_run());
    assert_eq!(definition, dataset::workflow_definition());
}
