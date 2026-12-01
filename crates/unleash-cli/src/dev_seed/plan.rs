// SPDX-License-Identifier: Apache-2.0
//! Plan déterministe de l'amorçage : dix-sept commandes aux identités stables, dans un ordre fixe.
//!
//! Chaque commande passe par le protocole typé : nom d'opération du catalogue, enveloppes du
//! protocole et DTO de profil fournisseur. Le daemon reste seul à décider de chaque effet.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use unleash_client::UnleashClient;
use unleash_domain::{AuthorityGeneration, ProjectId, Revision, Sha256Digest};
use unleash_protocol::{CommandEnvelope, OperationName, ProtocolVersion, canonical_sha256};
use uuid::Uuid;

use super::{
    DevSeedError,
    daemon::SeedDaemon,
    dataset::{self, PolicySeed, ProjectSeed, ProviderSeed},
    fixture::{self, BRANCH},
};

/// Racine fictive sur laquelle le plan est décrit pour son empreinte.
const FINGERPRINT_ROOT: &str = "<racine>";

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
    /// Lie la fixture du projet alpha d'une racine à la lignée d'autorité lue au handshake.
    pub(super) fn new(generation: AuthorityGeneration, root: &Path) -> Self {
        Self::on(
            generation,
            fixture::workspace(root),
            fixture::repository(root),
        )
    }

    /// Le plan décrit pour l'empreinte : une racine fictive et une lignée nulle, deux valeurs
    /// qui ne dépendent d'aucune base.
    fn fingerprint() -> Self {
        let root = Path::new(FINGERPRINT_ROOT);
        Self::on(
            AuthorityGeneration::from_uuid(Uuid::nil()),
            fixture::workspace(root),
            fixture::repository(root),
        )
    }

    fn on(generation: AuthorityGeneration, workspace: PathBuf, repository: PathBuf) -> Self {
        let sources = workspace.join("src");
        Self {
            generation,
            workspace,
            sources,
            repository,
        }
    }
}

/// Empreinte canonique (RFC 8785, SHA-256) du plan du jeu courant, inscrite dans le marqueur de
/// la racine. Elle est indépendante de la base : les chemins y sont décrits relativement à une
/// racine fictive et la lignée d'autorité, propre à chaque base, vaut nulle. Un jeu modifié
/// change l'empreinte, et la base posée par un autre plan est refusée plutôt que rejouée en
/// silence.
///
/// # Errors
/// Charge utile hors d'un objet JSON ou non canonisable.
pub(super) fn plan_digest() -> Result<Sha256Digest, DevSeedError> {
    let context = Context::fingerprint();
    let steps = core(&context)?;
    let document = document(&context, &steps)?;
    canonical_sha256(&document)
        .map_err(|error| DevSeedError::Dataset(format!("empreinte du plan : {error}")))
}

/// Le plan entier en un document : nom, opération, portée, cible, révision attendue et charge
/// utile de chaque pas, puis la politique de modèle telle que le jeu la déclare.
fn document(context: &Context, steps: &[Step]) -> Result<Vec<Value>, DevSeedError> {
    let mut document: Vec<Value> = steps
        .iter()
        .map(|step| {
            json!({
                "step": step.name,
                "operation": step.operation.as_str(),
                "project": step.envelope.project_id,
                "aggregate": if step.envelope.aggregate_id == context.generation.as_uuid() {
                    json!("authority")
                } else {
                    json!(step.envelope.aggregate_id)
                },
                "expected_revision": step.envelope.expected_revision,
                "payload": step.envelope.payload,
            })
        })
        .collect();
    let policy = dataset::model_policy();
    let declared: Vec<Value> = policy
        .allowed
        .iter()
        .map(|profile_id| json!({"profile_id": profile_id, "profile_version": 1}))
        .collect();
    let fallback = json!({"profile_id": policy.fallback, "profile_version": 1});
    document.push(json!({
        "step": "policy.model",
        "operation": OperationName::SetSettings.as_str(),
        "project": Value::Null,
        "aggregate": "authority",
        "expected_revision": Revision::INITIAL,
        "payload": publication(&declared, &fallback)?,
    }));
    Ok(document)
}

/// Charge utile de publication de la politique de modèle, sur les réglages de l'utilisateur.
fn publication(allowed: &[Value], fallback: &Value) -> Result<Map<String, Value>, DevSeedError> {
    let policy = dataset::model_policy();
    let limits = policy.limits;
    object(&json!({
        "scope_kind": "user",
        "scope_id": "default",
        "patch": {"model_policy_version": {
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
        }},
    }))
}

/// Les seize premières commandes déterministes du plan : projets, missions, profils,
/// politiques, brouillon/validation/publication du workflow alpha et création du run prêt à
/// démarrer. Aucune ne lit la base.
///
/// # Errors
/// Charge utile hors d'un DTO du protocole.
pub(super) fn core(context: &Context) -> Result<Vec<Step>, DevSeedError> {
    let mut plan = Plan::new(context.generation);
    plan.projects(context)?;
    plan.missions()?;
    plan.profiles()?;
    plan.policies()?;
    plan.workflow_and_run()?;
    Ok(plan.steps)
}

/// Dix-septième commande : la politique de modèle, qui référence l'empreinte exacte des profils
/// configurés. Elle se construit une fois le daemon passé par [`core`].
///
/// # Errors
/// Lecture d'un profil configuré refusée, ou charge utile hors d'un DTO du protocole.
pub(super) async fn model_policy(
    client: &mut UnleashClient,
    context: &Context,
) -> Result<Step, DevSeedError> {
    Plan::new(context.generation).model_policy(client).await
}

/// Cible d'une commande et révision attendue de l'agrégat.
#[derive(Clone, Copy)]
struct Target {
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
}

impl Target {
    /// Un agrégat qui est le projet lui-même.
    fn project(project_id: ProjectId, expected_revision: Revision) -> Self {
        Self {
            project_id: Some(project_id),
            aggregate_id: project_id.as_uuid(),
            expected_revision,
        }
    }

    /// Un agrégat rattaché à un projet : mission ou profil d'une portée de projet.
    fn scoped(project_id: ProjectId, aggregate_id: Uuid, expected_revision: Revision) -> Self {
        Self {
            project_id: Some(project_id),
            aggregate_id,
            expected_revision,
        }
    }

    /// Un agrégat sans projet : profil global, politique globale ou réglage utilisateur.
    fn global(aggregate_id: Uuid, expected_revision: Revision) -> Self {
        Self {
            project_id: None,
            aggregate_id,
            expected_revision,
        }
    }
}

struct Plan {
    generation: AuthorityGeneration,
    steps: Vec<Step>,
}

impl Plan {
    fn new(generation: AuthorityGeneration) -> Self {
        Self {
            generation,
            steps: Vec::new(),
        }
    }

    // Le numéro du pas fixe l'identité de la commande : un rejeu la rend reconnaissable.
    fn step(
        &self,
        index: usize,
        name: &'static str,
        operation: OperationName,
        target: Target,
        payload: Map<String, Value>,
    ) -> Step {
        Step {
            name,
            operation,
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: dataset::request_id(index),
                command_id: dataset::command_id(index),
                authority_generation: self.generation,
                actor_ref: None,
                project_id: target.project_id,
                aggregate_id: target.aggregate_id,
                expected_revision: target.expected_revision,
                command_type: operation.as_str().to_owned(),
                payload,
            },
        }
    }

    fn push(
        &mut self,
        name: &'static str,
        operation: OperationName,
        target: Target,
        payload: Map<String, Value>,
    ) {
        let index = self.steps.len() + 1;
        let step = self.step(index, name, operation, target, payload);
        self.steps.push(step);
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
        self.mission("mission.alpha", &alpha, true)?;
        self.mission("mission.beta", &beta, false)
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

    fn workflow_and_run(&mut self) -> Result<(), DevSeedError> {
        let seed = dataset::workflow_run();
        let definition = dataset::workflow_definition();
        let text = serde_json::to_string_pretty(&definition)
            .map_err(|error| DevSeedError::Dataset(format!("brouillon de workflow : {error}")))?;
        let normalized_digest = canonical_sha256(&definition)
            .map_err(|error| DevSeedError::Dataset(format!("empreinte du workflow : {error}")))?;
        let scope_manifest = json!({
            "schema_version": 1,
            "mission_id": seed.mission_id,
            "mission_revision": 1,
            "scopes": {
                "implementation": {
                    "scope_id": seed.project_id,
                    "scope_revision": 2,
                }
            }
        });
        let scope_ref = canonical_sha256(&scope_manifest)
            .map_err(|error| DevSeedError::Dataset(format!("empreinte de portée : {error}")))?;

        self.push(
            "workflow.alpha.draft",
            OperationName::CreateWorkflowDraft,
            Target::scoped(seed.project_id, seed.draft_id.as_uuid(), Revision::INITIAL),
            object(&json!({
                "source": {"kind": "text", "text": text},
            }))?,
        );
        self.push(
            "workflow.alpha.validate",
            OperationName::ValidateWorkflowDraft,
            Target::scoped(
                seed.project_id,
                seed.validation_report_id,
                Revision::INITIAL,
            ),
            object(&json!({
                "draft_id": seed.draft_id,
                "draft_revision": 1,
                "catalogue_snapshot_ref": Value::Null,
            }))?,
        );
        self.push(
            "workflow.alpha.publish",
            OperationName::PublishWorkflowVersion,
            Target::scoped(seed.project_id, seed.draft_id.as_uuid(), Revision::new(1)),
            object(&json!({
                "draft_id": seed.draft_id,
                "draft_revision": 1,
                "validation_report_id": seed.validation_report_id,
                "normalized_digest": normalized_digest,
                "workflow_id": seed.workflow_id,
                "expected_previous_version": 0,
            }))?,
        );
        self.push(
            "run.alpha.create",
            OperationName::CreateRun,
            Target::scoped(seed.project_id, seed.run_id.as_uuid(), Revision::INITIAL),
            object(&json!({
                "mission_id": seed.mission_id,
                "source": {
                    "kind": "workflow_version",
                    "id": seed.workflow_id,
                    "version": seed.version,
                    "digest": normalized_digest,
                },
                "purpose": "operational",
                "predecessor_run_id": Value::Null,
                "selection_reason": seed.selection_reason,
                "scope_ref": scope_ref,
            }))?,
        );
        Ok(())
    }

    async fn model_policy(&self, client: &mut UnleashClient) -> Result<Step, DevSeedError> {
        let policy = dataset::model_policy();
        let mut allowed = Vec::new();
        let mut fallback = None;
        for profile_id in policy.allowed {
            let view = SeedDaemon::query(
                client,
                OperationName::GetProviderProfile,
                None,
                object(&json!({"profile_id": profile_id, "profile_version": 1}))?,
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
        let payload = publication(&allowed, &fallback)?;
        Ok(self.step(
            dataset::STEP_COUNT,
            "policy.model",
            OperationName::SetSettings,
            Target::global(self.generation.as_uuid(), Revision::INITIAL),
            payload,
        ))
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
        let created = object(&json!({"name": project.name, "weight": project.weight}))?;
        self.push(
            create,
            OperationName::CreateProject,
            Target::project(id, Revision::INITIAL),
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
        let definition = object(&json!({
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
            Target::project(id, Revision::new(1)),
            definition,
        );
        Ok(())
    }

    fn mission(
        &mut self,
        name: &'static str,
        project: &ProjectSeed,
        scoped: bool,
    ) -> Result<(), DevSeedError> {
        let mission = project.mission;
        let payload = if scoped {
            object(&json!({
                "completion_policy": mission.completion_policy,
                "state": mission.state,
                "scopes": {
                    "implementation": {"kind": "project", "revision": 2},
                },
            }))?
        } else {
            object(&json!({
                "completion_policy": mission.completion_policy,
                "state": mission.state,
            }))?
        };
        self.push(
            name,
            OperationName::AssignMission,
            Target::scoped(project.id, mission.id.as_uuid(), Revision::INITIAL),
            payload,
        );
        Ok(())
    }

    fn profile(&mut self, name: &'static str, profile: &ProviderSeed) -> Result<(), DevSeedError> {
        // Le DTO typé du protocole est le seul chemin vers la charge utile du profil.
        let payload = serde_json::to_value(&profile.payload)
            .map_err(|error| DevSeedError::Dataset(error.to_string()))?;
        let target = profile.scope.map_or_else(
            || Target::global(profile.profile_id, Revision::INITIAL),
            |scope| Target::scoped(scope, profile.profile_id, Revision::INITIAL),
        );
        self.push(
            name,
            OperationName::SetProviderProfile,
            target,
            object(&payload)?,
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
        let target = policy.scope.map_or_else(
            || Target::global(self.generation.as_uuid(), Revision::INITIAL),
            |scope| Target::project(scope, Revision::INITIAL),
        );
        let payload = object(&json!({
            "scope_kind": scope_kind,
            "scope_id": scope_id,
            "isolation_mode": policy.isolation_mode,
            "policy_version": policy.policy_version,
            "reason": policy.reason,
        }))?;
        self.push(name, OperationName::SetPolicy, target, payload);
        Ok(())
    }
}

fn object(value: &Value) -> Result<Map<String, Value>, DevSeedError> {
    value
        .as_object()
        .cloned()
        .ok_or_else(|| DevSeedError::Dataset(String::from("charge utile hors d'un objet JSON")))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ADR-23 — L'empreinte du plan est stable, et toute charge utile changée la change.
    #[test]
    fn plan_digest_is_stable_and_tracks_every_step() {
        let digest = plan_digest().unwrap();
        assert_eq!(plan_digest().unwrap(), digest);
        let context = Context::fingerprint();
        let steps = core(&context).unwrap();
        let mut document = document(&context, &steps).unwrap();
        assert_eq!(canonical_sha256(&document).unwrap(), digest);
        assert_eq!(document.len(), dataset::STEP_COUNT);
        let payload = document
            .first_mut()
            .and_then(|first| first.get_mut("payload"));
        let Some(Value::Object(payload)) = payload else {
            panic!("la charge utile du premier pas est attendue");
        };
        payload.insert(String::from("weight"), json!(99));
        assert_ne!(canonical_sha256(&document).unwrap(), digest);
    }
}
