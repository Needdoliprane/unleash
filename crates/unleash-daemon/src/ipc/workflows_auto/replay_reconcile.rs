// SPDX-License-Identifier: Apache-2.0
//! Real bounded local CSV reconciliation for the durable replay driver.

use super::{
    ActionInvocationOutcome, AutomationError, BatchSummary, BeginMechanicalActionOutcome,
    DurableReplayPort, EffectStatus, FinishMechanicalItemActionRequest, ModelDispatchGate,
    NullModelPort, TargetObservation, Value, map_store_err_to_automation,
};
use unleash_domain::{ActionId, CommandId, Sha256Digest};
use unleash_harness::ast::{ActionInput, ActionNode};
use unleash_harness::engine::automation::csv::CsvParseProfile;
use unleash_harness::engine::automation::replay::{ReconcileCsvConfig, execute_reconcile_csv};
use unleash_harness::templates::ReconcileCsvParams;
use unleash_protocol::canonical_sha256;

fn input_error(message: impl Into<String>) -> AutomationError {
    AutomationError::InputInvalid {
        message: message.into(),
    }
}

impl DurableReplayPort<'_> {
    pub(super) fn execute_reconciliation(
        &mut self,
        leaf_id: &str,
        effect_key: &str,
        batch: Option<&BatchSummary>,
    ) -> Result<ActionInvocationOutcome, AutomationError> {
        if let Some(outputs) = self.observed_outputs.get(effect_key) {
            return reconciliation_outcome(outputs);
        }
        let node = self
            .reconciliation_nodes
            .get(leaf_id)
            .cloned()
            .ok_or_else(|| {
                input_error("action de rapprochement absente de la définition engagée")
            })?;
        let store = &self.runtime.store;
        if node.retry_policy() == unleash_harness::ast::RetryPolicy::Never
            && let Some((code, bounds)) = store
                .replay_reconciliation_failure(self.run_id, effect_key)
                .map_err(map_store_err_to_automation)?
        {
            let reason = format!("échec du rapprochement `{leaf_id}` observé avant reprise");
            return Err(match (code.as_str(), bounds) {
                (_, Some((actual, limit))) => AutomationError::BoundExceeded {
                    resource: "rapprochement CSV",
                    actual: u64::from(actual),
                    limit: u64::from(limit),
                },
                ("STALE_EVIDENCE", _) => AutomationError::StaleEvidence { reason },
                ("AUTOMATION_INPUT_INVALID", _) => input_error(reason),
                _ => AutomationError::ContractViolation { reason },
            });
        }
        let (project, expected_right) = self.authorize_reconciliation(leaf_id, &node)?;
        let action_id = match self.begin_action(leaf_id, node.scope_key().as_str(), effect_key)? {
            BeginMechanicalActionOutcome::Dispatched { action_id, .. } => action_id,
            BeginMechanicalActionOutcome::AlreadyConfirmed { action_id } => {
                let state = self
                    .runtime
                    .store
                    .inspect_mechanical_replay_state(self.run_id)
                    .map_err(map_store_err_to_automation)?;
                let outputs = state
                    .actions
                    .into_iter()
                    .find(|action| action.action_id == action_id)
                    .and_then(|action| action.outputs)
                    .ok_or_else(|| AutomationError::GuardUnknown {
                        reason:
                            "rapport de rapprochement confirmé mais sorties retenues indisponibles"
                                .to_owned(),
                    })?;
                let outcome = reconciliation_outcome(&outputs)?;
                self.observed_outputs.insert(effect_key.to_owned(), outputs);
                return Ok(outcome);
            }
        };
        let request = FinishMechanicalItemActionRequest {
            action_id,
            replay_worker_id: self.worker_id,
            lease_id: self.lease_id,
            fence: self.fence,
            outcome_state: "observed_success".to_owned(),
            advance_item: None,
        };
        let (mut outputs, report) =
            match self.produce_reconciliation(&node, action_id, &project, expected_right) {
                Ok(result) => result,
                Err(error) => {
                    let mut failed = request;
                    "observed_failure".clone_into(&mut failed.outcome_state);
                    let mut cause = serde_json::Map::new();
                    cause.insert("failure_code".into(), error.reason_code().into());
                    if let AutomationError::BoundExceeded { actual, limit, .. } = error {
                        cause.insert("actual".into(), actual.into());
                        cause.insert("limit".into(), limit.into());
                    }
                    let result =
                        store.finish_mechanical_item_action_with_outputs(failed, cause.into());
                    let cursor = self.handle_finish_action_result(action_id, result)?;
                    let _ = self.ev_tx.blocking_send(cursor);
                    return Err(error);
                }
            };
        if let Some(batch) = batch {
            let fields =
                outputs
                    .as_object_mut()
                    .ok_or_else(|| AutomationError::ContractViolation {
                        reason: "sorties de rapprochement non objet".to_owned(),
                    })?;
            fields.insert("batch_start".to_owned(), batch.start_index.into());
            fields.insert("batch_end".to_owned(), batch.end_exclusive.into());
        }
        let result = self
            .runtime
            .store
            .finish_mechanical_item_action_with_report(request, outputs.clone(), &report);
        let cursor = self.handle_finish_action_result(action_id, result)?;
        let _ = self.ev_tx.blocking_send(cursor);
        let outcome = reconciliation_outcome(&outputs)?;
        self.observed_outputs.insert(effect_key.to_owned(), outputs);
        self.confirmed_keys.insert(effect_key.to_owned());
        Ok(outcome)
    }

    fn authorize_reconciliation(
        &self,
        leaf_id: &str,
        node: &ActionNode,
    ) -> Result<(unleash_store::ProjectRecord, Option<Sha256Digest>), AutomationError> {
        let project = self
            .runtime
            .store
            .get_project(self.project_id)
            .map_err(map_store_err_to_automation)?;
        let snapshot = self
            .runtime
            .store
            .get_run_snapshot(self.run_id, self.project_id, None)
            .map_err(map_store_err_to_automation)?;
        let plan =
            snapshot
                .value
                .plan
                .as_ref()
                .ok_or_else(|| AutomationError::PermissionDenied {
                    reason: "plan engagé absent : aucune lecture de source autorisée".to_owned(),
                })?;
        let scope = plan
            .get("scopes")
            .and_then(|scopes| scopes.get(node.scope_key().as_str()))
            .ok_or_else(|| AutomationError::PermissionDenied {
                reason: "scope de rapprochement absent, étranger ou révision projet divergente"
                    .to_owned(),
            })?;
        if scope.get("scope_id").and_then(Value::as_str)
            != Some(self.project_id.to_string().as_str())
            || scope.get("scope_revision").and_then(Value::as_u64)
                != Some(project.revision.as_u64())
        {
            return Err(AutomationError::PermissionDenied {
                reason: "scope de rapprochement absent, étranger ou révision projet divergente"
                    .to_owned(),
            });
        }
        let right = plan
            .get("reconciliation_sources")
            .and_then(|sources| sources.get(leaf_id))
            .and_then(Value::as_str)
            .and_then(|digest| digest.parse().ok());
        Ok((project, right))
    }

    fn produce_reconciliation(
        &self,
        node: &ActionNode,
        action_id: ActionId,
        project: &unleash_store::ProjectRecord,
        expected_right: Option<Sha256Digest>,
    ) -> Result<(Value, Value), AutomationError> {
        let data = self
            .reconciliation_inputs
            .as_ref()
            .ok_or_else(|| input_error("le rapprochement exige une révision CSV épinglée"))?;
        if Sha256Digest::from_bytes(&data.data_bytes) != data.data_content_hash {
            return Err(input_error(
                "empreinte de la révision CSV épinglée divergente",
            ));
        }
        match node.inputs().get("data_revision") {
            Some(ActionInput::Path { path }) if path.as_str() == "/input/data_revision_id" => {}
            Some(ActionInput::Literal(Value::String(id))) if id == &data.data_revision_id => {}
            _ => {
                return Err(input_error(
                    "entrée data_revision incompatible avec la révision engagée",
                ));
            }
        }
        let params = reconciliation_params(node)?;
        let max_items = usize::try_from(params.max_items)
            .map_err(|_| input_error("borne de lignes CSV hors capacité locale"))?;
        let left_profile =
            super::super::data::parse_profile_for_hash(data.parser_profile_hash, max_items)
                .ok_or_else(|| input_error("profil de la révision CSV épinglée inconnu"))?;
        if left_profile.separator != params.separator {
            return Err(input_error(
                "séparateur de la révision CSV divergent du contrat",
            ));
        }
        let right = if params.left_source == params.right_source {
            data.data_bytes.clone()
        } else {
            let expected_right_digest =
                expected_right.ok_or_else(|| AutomationError::StaleEvidence {
                    reason: format!(
                        "source CSV droite `{}` non épinglée dans l'aperçu avant StartRun",
                        params.right_source
                    ),
                })?;
            // Existing confined project reader; this identifier only correlates a local diagnostic
            // to its initiating action and is never persisted as a command receipt.
            let bytes = super::super::data::read_project_relative_file(
                project,
                params.right_source.as_str(),
                CommandId::from_uuid(action_id.as_uuid()),
            )
            .map_err(|error| {
                input_error(format!(
                    "source CSV droite indisponible ou refusée : {}",
                    error.message
                ))
            })?;
            let actual_right_digest = Sha256Digest::from_bytes(&bytes);
            if actual_right_digest != expected_right_digest {
                return Err(AutomationError::StaleEvidence {
                    reason: format!(
                        "empreinte de la source CSV droite `{}` divergente de l'aperçu épinglé (attendu {expected_right_digest}, observé {actual_right_digest})",
                        params.right_source
                    ),
                });
            }
            bytes
        };
        let config = ReconcileCsvConfig {
            left_profile,
            right_profile: CsvParseProfile {
                separator: params.separator,
                ..CsvParseProfile::default()
            },
            join_key: params.join_key,
            compare_columns: params.compare_columns,
            amount_columns: params.amount_columns,
            duplicate_policy: params.duplicate_policy,
            max_items,
            max_bytes: params.max_bytes,
            max_steps: 50_000,
        };
        let mut null = NullModelPort;
        let mut gate = ModelDispatchGate::forbidden(&mut null);
        let report = execute_reconcile_csv(&data.data_bytes, &right, &config, &mut gate)?;
        if !report.verify_digest() {
            return Err(input_error(
                "empreinte du rapport de rapprochement invalide",
            ));
        }
        let report_value = serde_json::to_value(&report)
            .map_err(|_| input_error("rapport de rapprochement non sérialisable"))?;
        let report_content_hash = canonical_sha256(&report_value)
            .map_err(|_| input_error("empreinte CAS du rapport impossible"))?;
        let outputs = serde_json::json!({
            "report_complete": true, "report_content_hash": report_content_hash,
            "report_digest": report.report_digest,
            "left_source_digest": report.left_source_digest, "right_source_digest": report.right_source_digest,
            "data_revision_id": data.data_revision_id, "summary": report.summary,
            "all_matched": report.all_matched, "mutation_count": 0,
        });
        Ok((outputs, report_value))
    }
}

fn reconciliation_params(node: &ActionNode) -> Result<ReconcileCsvParams, AutomationError> {
    let mut params = serde_json::Map::new();
    for key in [
        "left_source",
        "right_source",
        "join_key",
        "compare_columns",
        "amount_columns",
        "separator",
        "duplicate_policy",
        "max_items",
        "max_bytes",
    ] {
        match node.inputs().get(key) {
            Some(ActionInput::Literal(value)) => {
                params.insert(key.to_owned(), value.clone());
            }
            Some(ActionInput::Path { .. }) => {
                return Err(input_error(format!(
                    "paramètre {key} non littéral non pris en charge"
                )));
            }
            None => {}
        }
    }
    let params: ReconcileCsvParams = serde_json::from_value(Value::Object(params))
        .map_err(|error| input_error(format!("paramètres de rapprochement invalides : {error}")))?;
    params
        .validate()
        .map_err(|error| input_error(error.to_string()))?;
    Ok(params)
}

fn reconciliation_outcome(outputs: &Value) -> Result<ActionInvocationOutcome, AutomationError> {
    let unavailable = || AutomationError::GuardUnknown {
        reason: "référence du rapport retenu ou révision engagée indisponible".to_owned(),
    };
    let hash = outputs
        .get("report_content_hash")
        .and_then(Value::as_str)
        .ok_or_else(unavailable)?;
    let _: Sha256Digest = hash.parse().map_err(|_| unavailable())?;
    let revision = outputs
        .get("data_revision_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(unavailable)?;
    Ok(ActionInvocationOutcome {
        target: TargetObservation::UniqueMatch {
            target_id: format!("reconciliation:{hash}"),
            business_identity: revision.to_owned(),
        },
        effect: EffectStatus::Succeeded,
        mutation_count: 0,
    })
}
