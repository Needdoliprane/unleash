// SPDX-License-Identifier: Apache-2.0
//! Plan déterministe de l'amorçage : treize commandes aux identités stables, dans un ordre fixe.
//!
//! Chaque commande passe par le protocole typé : nom d'opération du catalogue, enveloppes du
//! protocole et DTO de profil fournisseur. Le daemon reste seul à décider de chaque effet.

use std::path::PathBuf;

use serde_json::{Map, Value, json};
use unleash_domain::{AuthorityGeneration, ProjectId, Revision};
use unleash_protocol::{CommandEnvelope, OperationName, ProtocolVersion};
use uuid::Uuid;

use super::{
    DevSeedError,
    daemon::SeedDaemon,
    dataset::{self, PolicySeed, ProjectSeed, ProviderSeed},
    fixture::BRANCH,
};

/// Une commande du plan et son identité stable.
#[derive(Debug)]
pub(super) struct Step {
    /// Nom lisible du pas, unique dans le plan.
    pub name: &'static str,
    /// Opération du catalogue.
    pub operation: OperationName,
    /// Enveloppe complète de la commande.
    pub envelope: CommandEnvelope,
}

/// Ce qui dépend de la base amorcée : sa lignée d'autorité et sa fixture locale.
#[derive(Debug)]
pub(super) struct Context {
    /// Lignée d'autorité du daemon éphémère.
    pub generation: AuthorityGeneration,
    /// Espace de travail du projet alpha.
    pub workspace: PathBuf,
    /// Sources hors dépôt du projet alpha.
    pub sources: PathBuf,
    /// Dépôt Git de fixture du projet alpha.
    pub repository: PathBuf,
}

impl Context {
    /// Lie la fixture du projet alpha à la lignée d'autorité lue au handshake.
    pub(super) fn new(
        generation: AuthorityGeneration,
        workspace: PathBuf,
        repository: PathBuf,
    ) -> Self {
        let sources = workspace.join("src");
        Self {
            generation,
            workspace,
            sources,
            repository,
        }
    }
}

/// Construit le plan complet : projets, missions, profils, politiques, puis la politique de
/// modèle, qui référence l'empreinte exacte des profils configurés.
///
/// # Errors
/// Charge utile hors d'un DTO du protocole, ou lecture d'un profil configuré refusée.
pub(super) async fn steps(
    daemon: &mut SeedDaemon,
    context: &Context,
) -> Result<Vec<Step>, DevSeedError> {
    let mut plan = Plan {
        generation: context.generation,
        steps: Vec::with_capacity(dataset::STEP_COUNT),
    };
    plan.projects(context)?;
    plan.missions()?;
    plan.profiles()?;
    plan.policies()?;
    plan.model_policy(daemon).await?;
    Ok(plan.steps)
}

struct Plan {
    generation: AuthorityGeneration,
    steps: Vec<Step>,
}

impl Plan {
    // Le numéro du pas fixe l'identité de la commande : un rejeu la rend reconnaissable.
    fn push(
        &mut self,
        name: &'static str,
        operation: OperationName,
        project_id: Option<ProjectId>,
        aggregate_id: Uuid,
        expected_revision: Revision,
        payload: Map<String, Value>,
    ) {
        let step = self.steps.len() + 1;
        self.steps.push(Step {
            name,
            operation,
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: dataset::request_id(step),
                command_id: dataset::command_id(step),
                authority_generation: self.generation,
                actor_ref: None,
                project_id,
                aggregate_id,
                expected_revision,
                command_type: operation.as_str().to_owned(),
                payload,
            },
        });
    }

    fn projects(&mut self, context: &Context) -> Result<(), DevSeedError> {
        let [alpha, beta] = dataset::projects();
        self.project(
            "project.alpha.create",
            "project.alpha.revise",
            &alpha,
            Some(("alpha", context)),
        )?;
        self.project("project.beta.create", "project.beta.revise", &beta, None)
    }

    fn missions(&mut self) -> Result<(), DevSeedError> {
        let [alpha, beta] = dataset::projects();
        self.mission("mission.alpha", &alpha)?;
        self.mission("mission.beta", &beta)
    }

    fn profiles(&mut self) -> Result<(), DevSeedError> {
        let names = [
            "profile.ollama",
            "profile.lmstudio",
            "profile.llamacpp",
            "profile.ollama-alpha",
        ];
        let profiles = dataset::provider_profiles()?;
        for (name, profile) in names.into_iter().zip(profiles) {
            self.profile(name, &profile)?;
        }
        Ok(())
    }

    fn policies(&mut self) -> Result<(), DevSeedError> {
        let [global, beta] = dataset::policies();
        self.policy("policy.global", &global)?;
        self.policy("policy.beta", &beta)
    }

    async fn model_policy(&mut self, daemon: &mut SeedDaemon) -> Result<(), DevSeedError> {
        let policy = dataset::model_policy();
        let mut allowed = Vec::new();
        let mut fallback = None;
        for profile_id in policy.allowed {
            let view = daemon
                .query(
                    OperationName::GetProviderProfile,
                    None,
                    object(json!({"profile_id": profile_id, "profile_version": 1}))?,
                )
                .await?;
            let digest = view.get("configuration_digest").cloned().ok_or_else(|| {
                DevSeedError::Dataset(format!("profil {profile_id} configuré sans empreinte"))
            })?;
            let reference = json!({
                "profile_id": profile_id,
                "profile_version": 1,
                "digest": digest,
            });
            if profile_id == policy.fallback {
                fallback = Some(reference.clone());
            }
            allowed.push(reference);
        }
        let fallback = fallback.ok_or_else(|| {
            DevSeedError::Dataset(String::from(
                "le profil de repli doit figurer parmi les profils autorisés",
            ))
        })?;
        let limits = policy.limits;
        let publication = json!({
            "operation": "publish",
            "policy_id": policy.policy_id,
            "allowed_profiles": allowed,
            "allowed_capabilities": policy.allowed_capabilities,
            "fallback_profiles": [fallback],
            "limits": {
                "max_llm_calls": limits.max_llm_calls,
                "max_output_tokens": limits.max_output_tokens,
                "max_cost_microusd": limits.max_cost_microusd,
                "max_duration_seconds": limits.max_duration_seconds,
            },
        });
        let payload = object(json!({
            "scope_kind": "user",
            "scope_id": "default",
            "patch": {"model_policy_version": publication},
        }))?;
        self.push(
            "policy.model",
            OperationName::SetSettings,
            None,
            self.generation.as_uuid(),
            Revision::INITIAL,
            payload,
        );
        Ok(())
    }

    // La création porte le projet à la révision 1 ; la définition complète remplace celle-ci.
    fn project(
        &mut self,
        create: &'static str,
        revise: &'static str,
        project: &ProjectSeed,
        fixture: Option<(&'static str, &Context)>,
    ) -> Result<(), DevSeedError> {
        let id = project.id;
        let created = object(json!({"name": project.name, "weight": project.weight}))?;
        self.push(
            create,
            OperationName::CreateProject,
            Some(id),
            id.as_uuid(),
            Revision::INITIAL,
            created,
        );
        let (primary_root_path, sources, repositories) = match fixture {
            Some((repo_id, context)) => (
                json!(context.workspace),
                json!([{
                    "kind": "directory",
                    "path_or_uri": context.sources,
                    "label": "sources",
                    "read_only": false,
                }]),
                json!([{
                    "repo_id": repo_id,
                    "root_path": context.repository,
                    "default_branch": BRANCH,
                }]),
            ),
            None => (Value::Null, json!([]), json!([])),
        };
        let definition = object(json!({
            "name": project.name,
            "description": project.description,
            "weight": project.weight,
            "primary_root_path": primary_root_path,
            "sources": sources,
            "repositories": repositories,
            "settings_json": {},
        }))?;
        self.push(
            revise,
            OperationName::ReviseProject,
            Some(id),
            id.as_uuid(),
            Revision::new(1),
            definition,
        );
        Ok(())
    }

    fn mission(&mut self, name: &'static str, project: &ProjectSeed) -> Result<(), DevSeedError> {
        let mission = project.mission;
        let payload = object(json!({
            "completion_policy": mission.completion_policy,
            "state": mission.state,
        }))?;
        self.push(
            name,
            OperationName::AssignMission,
            Some(project.id),
            mission.id.as_uuid(),
            Revision::INITIAL,
            payload,
        );
        Ok(())
    }

    fn profile(&mut self, name: &'static str, profile: &ProviderSeed) -> Result<(), DevSeedError> {
        // Le DTO typé du protocole est le seul chemin vers la charge utile du profil.
        let payload = serde_json::to_value(&profile.payload)
            .map_err(|error| DevSeedError::Dataset(error.to_string()))?;
        self.push(
            name,
            OperationName::SetProviderProfile,
            profile.scope,
            profile.profile_id,
            Revision::INITIAL,
            object(payload)?,
        );
        Ok(())
    }

    fn policy(&mut self, name: &'static str, policy: &PolicySeed) -> Result<(), DevSeedError> {
        let scope_kind = if policy.scope.is_some() {
            "project"
        } else {
            "global"
        };
        let scope_id = policy
            .scope
            .map_or_else(|| String::from("global"), |id| id.to_string());
        let aggregate_id = policy
            .scope
            .map_or(self.generation.as_uuid(), |id| id.as_uuid());
        let payload = object(json!({
            "scope_kind": scope_kind,
            "scope_id": scope_id,
            "isolation_mode": policy.isolation_mode,
            "policy_version": policy.policy_version,
            "reason": policy.reason,
        }))?;
        self.push(
            name,
            OperationName::SetPolicy,
            policy.scope,
            aggregate_id,
            Revision::INITIAL,
            payload,
        );
        Ok(())
    }
}

fn object(value: Value) -> Result<Map<String, Value>, DevSeedError> {
    value
        .as_object()
        .cloned()
        .ok_or_else(|| DevSeedError::Dataset(String::from("charge utile hors d'un objet JSON")))
}
