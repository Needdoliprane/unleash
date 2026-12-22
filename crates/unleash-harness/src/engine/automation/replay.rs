// SPDX-License-Identifier: Apache-2.0
//! Exécuteur déterministe de replay sans modèle (`INV-059`, `INV-060`), itération bornée
//! `for_each` (`workflow-data-iteration.md`) et rapprochement `template.reconcile-csv`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, Write};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use unleash_domain::{
    ActionState, CommittedParallelJoin, ModelPolicy, ReconcileOutcome, Sha256Digest,
    StoppedForEachLoop,
};

use crate::ast::{
    ActionNode, ChoiceNode, Definition, ForEachNode, Join, Node, NodeKind, ParallelNode, RepeatNode,
};
use crate::engine::guard::{GuardTruth, ProjectionRead, evaluate_guard};
use crate::engine::workflow::{ChoiceSelection, select_choice};
use crate::profile::Profile;
use crate::templates::{DuplicateKeyPolicy, MAX_TEMPLATE_ITEMS, compute_activation_bound};
use crate::values::{ProjectionPath, Root};

use super::csv::{
    AutomationDataRevision, ColumnType, CsvColumnSchema, CsvDataRow, CsvParseProfile, CsvSchema,
    import_csv_revision,
};
use super::{
    AutomationError, ExecutionMode, ModelCallPort, ModelDispatchGate, OperationCapability,
    builtin_replay_capabilities, canonical_jcs_digest, validate_workflow_for_mode,
};

/// Capacité globale par défaut du pool partagé d'admission (`INV-012`, `Q-15`).
pub const DEFAULT_GLOBAL_ADMISSION_LIMIT: usize = 5;
/// Plafond absolu du pool global d'admission (`INV-012`, `Q-15`).
pub const MAX_GLOBAL_ADMISSION_LIMIT: usize = 50;
/// Limite par défaut de contextes navigateur simultanés (`ADR-16`).
pub const DEFAULT_BROWSER_CONTEXT_LIMIT: usize = 2;

/// Budget d'exécution bornée pour une itération `for_each` en mode replay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayExecutionBudget {
    /// Plafond d'éléments traités (`<= 10_000`).
    pub max_items: usize,
    /// Plafond d'octets JSON sérialisés pour la collection d'entrée.
    pub max_bytes: usize,
    /// Plafond d'activations cumulatives autorisées.
    pub max_steps: u64,
    /// Plafond de workers de replay simultanés (`<= 50`).
    pub max_concurrent_workers: usize,
}

impl Default for ReplayExecutionBudget {
    fn default() -> Self {
        Self {
            max_items: usize::try_from(MAX_TEMPLATE_ITEMS).unwrap_or(10_000),
            max_bytes: 10 * 1024 * 1024,
            max_steps: 100_000,
            max_concurrent_workers: 1,
        }
    }
}

/// Résumé d'un lot clos lors de l'exécution `for_each` v1.2 (`workflow-data-iteration.md`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchSummary {
    /// Index de début du lot (inclusif).
    pub start_index: usize,
    /// Index de fin du lot (exclusif).
    pub end_exclusive: usize,
    /// Nombre d'éléments achevés dans ce lot.
    pub completed_count: usize,
    /// Indique s'il s'agit du dernier lot de la collection.
    pub is_last: bool,
    /// Empreinte SHA-256 des résultats de ce lot.
    pub item_results_digest: Sha256Digest,
    /// Référence immuable publiée des résultats de ce lot dans le magasin d'objets (`ASTRA-035`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_results_ref: Option<String>,
}

/// Contexte immuable d'exécution d'un replay mécanique (`ASTRA-023`, `ASTRA-034`, `ASTRA-035`).
#[derive(Clone, Debug, Default)]
pub struct ReplayExecutionContext<'a> {
    /// Entrées JSON épinglées de `CreateRun.inputs`.
    pub pinned_inputs: Option<&'a serde_json::Map<String, Value>>,
    /// Faits/preuves admis résolus sans jamais muter les entrées épinglées (`ASTRA-034`).
    pub admitted_facts: Option<&'a serde_json::Map<String, Value>>,
    /// Référence de révision de données CSV lorsqu'issue d'une `AutomationVersion` (`ASTRA-035`).
    pub automation_data_revision_ref: Option<&'a str>,
    /// Empreinte SHA-256 de la révision de données CSV lorsqu'issue d'une `AutomationVersion`.
    pub automation_data_digest: Option<Sha256Digest>,
    /// Vrai si `items` provient d'une révision CSV `AutomationVersion` servie à `/input/rows`.
    pub has_automation_rows: bool,
}

/// Résultat global d'un bloc `for_each` en mode replay sans modèle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForEachExecutionResult {
    /// Nombre total d'éléments de la collection immuable.
    pub item_count: usize,
    /// Nombre d'éléments ayant achevé leur contrat avant clôture/arrêt.
    pub completed_count: usize,
    /// Nombre de lots `after_batch` clos.
    pub batch_count: usize,
    /// `true` uniquement si tous les éléments ont réussi leur contrat.
    pub all_items_completed: bool,
    /// Lots exécutés dans l'ordre déterministe.
    pub batches: Vec<BatchSummary>,
    /// Nombre d'appels modèle réellement émis (`0` garanti sous `forbidden`).
    pub model_dispatch_count: u64,
    /// Nombre de tentatives d'appel modèle refusées.
    pub model_denied_attempt_count: u64,
    /// Boucles `for_each` arrêtées explicitement dans des branches perdantes de jointures
    /// `parallel` satisfaites (`FIAB-1392`).
    #[serde(default)]
    pub stopped_loops: Vec<StoppedForEachLoop>,
}

/// Observation de résolution d'une cible avant mutation (`REQ-AUTO-009`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TargetObservation {
    /// Cible unique conforme à l'identité métier attendue.
    UniqueMatch {
        /// Identifiant technique ou sélecteur résolu.
        target_id: String,
        /// Identité métier observée (ex. SKU, numéro de compte).
        business_identity: String,
    },
    /// Aucune cible trouvée.
    Missing,
    /// Plusieurs candidats trouvés : sélection arbitraire interdite.
    Ambiguous {
        /// Nombre de candidats détectés.
        candidate_count: usize,
    },
    /// Cible unique mais portée métier divergente (dérive).
    IdentityDrift {
        /// Identité métier attendue.
        expected: String,
        /// Identité métier observée sur la cible.
        observed: String,
    },
}

/// Issue métier observée indépendamment du code de retour technique (`REQ-AUTO-010`, `REQ-AUTO-011`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EffectStatus {
    /// Postcondition métier vérifiée vraie.
    Succeeded,
    /// Geste/transport accepté mais résultat métier faux.
    BusinessMismatch {
        /// Description de l'écart métier.
        detail: String,
    },
    /// Issue externe inconnue (coupure, receipt perdu) — réconciliation requise.
    Unknown {
        /// Clé logique d'effet durable à verrouiller.
        effect_key: String,
    },
}

/// Résultat renvoyé par le port d'exécution mécanique pour un élément `for_each`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionInvocationOutcome {
    /// Résolution et contrôle d'identité de la cible.
    pub target: TargetObservation,
    /// Issue métier observée de l'effet.
    pub effect: EffectStatus,
    /// Nombre de mutations externes effectivement envoyées (`0` si bloqué avant effet).
    pub mutation_count: u64,
}

/// Port pur abstrait d'exécution des feuilles `action` d'un replay `for_each`.
pub trait ReplayActionPort {
    /// Vérifie que le port sait réellement produire l'opération atteinte, y compris à la reprise.
    ///
    /// # Errors
    /// Retourne une erreur explicite plutôt qu'un succès pour une opération indisponible.
    fn validate_action_implementation(&self, _leaf_id: &str) -> Result<(), AutomationError> {
        Ok(())
    }

    /// Sorties métier observées pour cette clé exacte, conservées par le producteur.
    /// Une absence ne transforme jamais le seul état d'effet en résultat métier.
    fn observed_outputs(&self, _effect_key: &str) -> Option<Value> {
        None
    }

    /// Exécute le corps mécanique pour un élément donné à `index`.
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si le port échoue à observer ou exécuter l'élément.
    fn execute_item(
        &mut self,
        step_id: &str,
        index: usize,
        item: &Value,
        scope_key: &str,
    ) -> Result<ActionInvocationOutcome, AutomationError>;

    /// Exécute l'action `after_batch` à la clôture d'un lot complet.
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si l'action de lot échoue.
    fn execute_batch_hook(
        &mut self,
        step_id: &str,
        batch: &BatchSummary,
    ) -> Result<(), AutomationError>;

    /// Contrôle coopératif d'interruption avant une activation (pause ou arrêt en cours).
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si le pilote doit interrompre et checkpointer l'exécution.
    fn checkpoint_poll(&mut self) -> Result<(), AutomationError> {
        Ok(())
    }

    /// Notifie l'entrée dans un bloc de contrôle (séquence, choix, parallèle, répétition,
    /// boucle `for_each`, nœud `fail`) avec son vecteur d'itération logique et sa tentative
    /// (`FIAB-1266`).
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si le plafond d'activations est dépassé ou si le pilote
    /// doit interrompre l'exécution.
    fn on_block_entered(
        &mut self,
        _node_id: &str,
        _node_kind: &'static str,
        _iteration_vector: &[u32],
        _step_attempt: u32,
    ) -> Result<(), AutomationError> {
        Ok(())
    }

    /// Variante d'exécution d'élément recevant la clé d'effet logique calculée par l'AST.
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si le port échoue à observer ou exécuter l'élément.
    fn execute_item_with_key(
        &mut self,
        step_id: &str,
        index: usize,
        item: &Value,
        scope_key: &str,
        _effect_key: &str,
    ) -> Result<ActionInvocationOutcome, AutomationError> {
        self.execute_item(step_id, index, item, scope_key)
    }

    /// Variante d'exécution de `after_batch` recevant la clé d'effet logique calculée par l'AST.
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si l'action de lot échoue.
    fn execute_batch_hook_with_key(
        &mut self,
        step_id: &str,
        batch: &BatchSummary,
        _effect_key: &str,
    ) -> Result<(), AutomationError> {
        self.execute_batch_hook(step_id, batch)
    }

    /// Notifie le port qu'une activation de boucle `for_each` démarre avec sa source exacte
    /// (`ASTRA-023`, `ASTRA-035`).
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si l'enregistrement du curseur d'activation échoue.
    fn on_for_each_loop_started(
        &mut self,
        _loop_activation_key: &str,
        _data_digest: &str,
        _item_count: usize,
        _data_revision_ref: &str,
    ) -> Result<(), AutomationError> {
        Ok(())
    }

    /// Notifie le port qu'un élément complet du `for_each` a réussi son sous-arbre `body`.
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si la persistance du curseur échoue.
    fn on_for_each_item_completed(
        &mut self,
        _loop_id: &str,
        _item_index: usize,
        _batch_size: usize,
        _has_after_batch: bool,
    ) -> Result<(), AutomationError> {
        Ok(())
    }

    /// Variante enrichie (`ASTRA-023` / `ASTRA-035`) permettant au port de publier l'artefact
    /// immuable `item_results_ref` du lot atomiquement avec l'avancement du curseur.
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si la persistance de l'artefact ou du curseur échoue.
    fn on_for_each_item_completed_with_results(
        &mut self,
        loop_activation_key: &str,
        item_index: usize,
        batch_size: usize,
        has_after_batch: bool,
        _batch_start: usize,
        _batch_results: &[Value],
    ) -> Result<Option<String>, AutomationError> {
        self.on_for_each_item_completed(
            loop_activation_key,
            item_index,
            batch_size,
            has_after_batch,
        )?;
        Ok(None)
    }

    /// Notifie le port que le sous-arbre `after_batch` complet d'un lot `for_each` a réussi.
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si la clôture du curseur de lot échoue.
    fn on_for_each_batch_completed(
        &mut self,
        _loop_id: &str,
        _batch: &BatchSummary,
    ) -> Result<(), AutomationError> {
        Ok(())
    }

    /// Notifie le port que l'activation complète d'une boucle `for_each` est close et permet
    /// d'obtenir la référence finale immuable `item_results_ref` (`ASTRA-035`).
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si la publication de l'artefact final échoue.
    fn on_for_each_loop_completed(
        &mut self,
        _loop_activation_key: &str,
        _data_revision_ref: &str,
        _all_item_results: &[Value],
    ) -> Result<Option<String>, AutomationError> {
        Ok(None)
    }

    /// Retourne une décision durable de jointure `parallel` déjà engagée pour cette activation
    /// (`FIAB-1391`), afin qu'aucune preuve ultérieure ni révision de fait ne réactive une branche
    /// écartée ou ne révoque une victoire acquise.
    fn committed_parallel_join(
        &mut self,
        _join_activation_key: &str,
    ) -> Option<CommittedParallelJoin> {
        None
    }

    /// Enregistre durablement la décision d'une jointure `parallel` venant d'atteindre son seuil
    /// (`FIAB-1391`).
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si la persistance de la décision échoue ou si le run est interrompu.
    fn on_parallel_join_committed(
        &mut self,
        _decision: &CommittedParallelJoin,
    ) -> Result<(), AutomationError> {
        Ok(())
    }

    /// Notifie le port des boucles `for_each` appartenant à des branches perdantes arrêtées
    /// définitivement après réussite d'une jointure `parallel` (`FIAB-1392`).
    ///
    /// # Errors
    /// Retourne [`AutomationError`] si l'enregistrement échoue ou si le run est interrompu.
    fn on_parallel_losing_branch_loops_stopped(
        &mut self,
        _stopped: &[StoppedForEachLoop],
    ) -> Result<(), AutomationError> {
        Ok(())
    }

    /// Transmet au port la projection immuable des résultats de nœuds à la clôture du corps
    /// (`BodyClosed`), avant l'évaluation de `completion.success_when` (`FIAB-1394`).
    fn on_body_closed_results(&mut self, _results: &BTreeMap<String, Value>) {}

    /// Trace optionnelle de fin d'activation d'un nœud AST (ex. qualification dry-run).
    fn on_node_completed(&mut self, _node_id: &str, _succeeded: bool) {}
}

/// Registre des barrières d'effets logiques empêchant tout retry aveugle sur `OutcomeUnknown`
/// (`REQ-AUTO-011`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectBarrierRegistry {
    effects: BTreeMap<String, ActionState>,
    #[serde(default)]
    aliases: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    logical_aliases: BTreeMap<String, String>,
}

impl EffectBarrierRegistry {
    /// Vérifie qu'une clé logique d'effet peut être dispatchée individuellement.
    ///
    /// # Errors
    /// Retourne [`AutomationError::UnresolvedEffect`] si l'effet est `OutcomeUnknown` ou `InFlight`,
    /// ou [`AutomationError::ContractViolation`] s'il a déjà abouti à `ObservedSuccess`.
    pub fn ensure_dispatchable(&self, effect_key: &str) -> Result<(), AutomationError> {
        match self.effects.get(effect_key) {
            Some(
                ActionState::Dispatching
                | ActionState::InFlight
                | ActionState::OutcomeUnknown
                | ActionState::CancelRequested,
            ) => Err(AutomationError::UnresolvedEffect {
                effect_key: self.preferred_reconcile_key(effect_key),
            }),
            Some(ActionState::ObservedSuccess) => Err(AutomationError::ContractViolation {
                reason: format!("effet `{effect_key}` déjà confirmé réussi ; répétition interdite"),
            }),
            Some(ActionState::Denied) => Err(AutomationError::PermissionDenied {
                reason: format!("effet `{effect_key}` formellement refusé"),
            }),
            None
            | Some(
                ActionState::Prepared
                | ActionState::Authorizing
                | ActionState::ApprovalRequired
                | ActionState::Authorized
                | ActionState::ObservedFailure
                | ActionState::Cancelled,
            ) => Ok(()),
        }
    }

    /// Lie bidirectionnellement deux clés d'effet (par exemple une clé d'item et un alias logique)
    /// afin que `reconcile` mette à jour toutes les clés corrélées.
    pub fn link_alias(&mut self, key_a: &str, key_b: &str) {
        if key_a == key_b {
            return;
        }
        let _ = self
            .aliases
            .entry(key_a.to_owned())
            .or_default()
            .insert(key_b.to_owned());
        let _ = self
            .aliases
            .entry(key_b.to_owned())
            .or_default()
            .insert(key_a.to_owned());
    }

    /// Marque un effet comme `OutcomeUnknown` jusqu'à réconciliation explicite.
    pub fn mark_unknown(&mut self, effect_key: impl Into<String>) {
        let _ = self
            .effects
            .insert(effect_key.into(), ActionState::OutcomeUnknown);
    }

    /// Marque simultanément une clé d'item et son alias logique comme `OutcomeUnknown` en les liant.
    pub fn mark_unknown_with_alias(
        &mut self,
        item_key: impl Into<String>,
        logical_key: impl Into<String>,
    ) {
        let item_key = item_key.into();
        let logical_key = logical_key.into();
        let _ = self
            .effects
            .insert(item_key.clone(), ActionState::OutcomeUnknown);
        let _ = self
            .effects
            .insert(logical_key.clone(), ActionState::OutcomeUnknown);
        if item_key != logical_key {
            self.link_alias(&item_key, &logical_key);
            let _ = self.logical_aliases.insert(item_key, logical_key);
        }
    }

    /// Marque un effet comme observé réussi.
    pub fn mark_succeeded(&mut self, effect_key: impl Into<String>) {
        let key = effect_key.into();
        if self.effects.get(&key) == Some(&ActionState::ObservedFailure) {
            for alias in self.connected_keys(&key) {
                if self.effects.get(&alias) == Some(&ActionState::ObservedFailure) {
                    let _ = self.effects.insert(alias, ActionState::ObservedSuccess);
                }
            }
        }
        let _ = self.effects.insert(key, ActionState::ObservedSuccess);
    }

    /// Marque un effet comme abandonné/refusé (`abandon_effect`) afin d'interdire tout re-dispatch.
    pub fn mark_abandoned(&mut self, effect_key: impl Into<String>) {
        let _ = self.effects.insert(effect_key.into(), ActionState::Denied);
    }

    /// Retourne la clé logique préférée (ou la clé d'item à défaut) pour guider la réconciliation.
    #[must_use]
    pub fn preferred_reconcile_key(&self, effect_key: &str) -> String {
        self.logical_aliases
            .get(effect_key)
            .cloned()
            .unwrap_or_else(|| effect_key.to_owned())
    }

    /// Liste triée des clés d'effets actuellement bloquées (`OutcomeUnknown` ou `InFlight`).
    #[must_use]
    pub fn pending_unknown_keys(&self) -> Vec<String> {
        self.effects
            .iter()
            .filter(|(_, state)| {
                matches!(state, ActionState::OutcomeUnknown | ActionState::InFlight)
            })
            .map(|(key, _)| key.clone())
            .collect()
    }

    fn connected_keys(&self, root: &str) -> Vec<String> {
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();
        let _ = visited.insert(root.to_owned());
        queue.push_back(root.to_owned());
        while let Some(current) = queue.pop_front() {
            if let Some(neighbors) = self.aliases.get(&current) {
                for next in neighbors {
                    if visited.insert(next.clone()) {
                        queue.push_back(next.clone());
                    }
                }
            }
        }
        visited.into_iter().collect()
    }

    /// Applique une réconciliation explicite sur un effet bloqué et propage aux clés liées
    /// (`REQ-AUTO-011`).
    ///
    /// # Errors
    /// Retourne [`AutomationError::UnresolvedEffect`] si l'issue reste `Unknown` ou `Conflict`,
    /// ou [`AutomationError::ContractViolation`] si la clé est absente.
    pub fn reconcile(
        &mut self,
        effect_key: &str,
        outcome: ReconcileOutcome,
    ) -> Result<ActionState, AutomationError> {
        let Some(current) = self.effects.get(effect_key).copied() else {
            return Err(AutomationError::ContractViolation {
                reason: format!("clé d'effet inconnue `{effect_key}`"),
            });
        };
        if current != ActionState::OutcomeUnknown && current != ActionState::InFlight {
            return Err(AutomationError::ContractViolation {
                reason: format!("l'effet `{effect_key}` n'est pas en attente de réconciliation"),
            });
        }
        let component = self.connected_keys(effect_key);
        let next = match outcome {
            ReconcileOutcome::ConfirmedSuccess => ActionState::ObservedSuccess,
            ReconcileOutcome::ConfirmedFailureNoEffect => ActionState::ObservedFailure,
            ReconcileOutcome::StillRunning => ActionState::InFlight,
            ReconcileOutcome::Conflict | ReconcileOutcome::Unknown => {
                for key in component {
                    let _ = self.effects.insert(key, ActionState::OutcomeUnknown);
                }
                return Err(AutomationError::UnresolvedEffect {
                    effect_key: effect_key.to_owned(),
                });
            }
        };
        for key in component {
            let _ = self.effects.insert(key, next);
        }
        Ok(next)
    }

    /// Retourne l'état enregistré pour une clé logique d'effet.
    #[must_use]
    pub fn state(&self, effect_key: &str) -> Option<ActionState> {
        self.effects.get(effect_key).copied()
    }
}

/// Nature d'une unité consommée dans le pool global partagé (`REQ-AUTO-007`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionUnitKind {
    /// Invocation d'agent logique (`N`, `N+1`, `N+2`).
    AgentInvocation,
    /// Worker mécanique de replay sans modèle.
    ReplayWorker,
    /// Sonde fournisseur (`provider_probe`).
    ProviderProbe,
}

/// Pool global d'admission partagé (5 par défaut, 50 max) et sous-pool navigateur (`ADR-13`, `ADR-16`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawAdmissionPool")]
pub struct AdmissionPool {
    global_limit: usize,
    browser_context_limit: usize,
    active_agents: BTreeSet<String>,
    active_replay_workers: BTreeSet<String>,
    active_probes: BTreeSet<String>,
    active_browser_contexts: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAdmissionPool {
    global_limit: usize,
    browser_context_limit: usize,
    active_agents: BTreeSet<String>,
    active_replay_workers: BTreeSet<String>,
    active_probes: BTreeSet<String>,
    active_browser_contexts: BTreeSet<String>,
}

impl TryFrom<RawAdmissionPool> for AdmissionPool {
    type Error = AutomationError;

    fn try_from(raw: RawAdmissionPool) -> Result<Self, Self::Error> {
        if raw.global_limit == 0 || raw.global_limit > MAX_GLOBAL_ADMISSION_LIMIT {
            return Err(AutomationError::BoundExceeded {
                resource: "global_admission_pool",
                actual: u64::try_from(raw.global_limit).unwrap_or(u64::MAX),
                limit: u64::try_from(MAX_GLOBAL_ADMISSION_LIMIT).unwrap_or(50),
            });
        }
        let active_total =
            raw.active_agents.len() + raw.active_replay_workers.len() + raw.active_probes.len();
        if active_total > MAX_GLOBAL_ADMISSION_LIMIT {
            return Err(AutomationError::BoundExceeded {
                resource: "global_admission_active_units",
                actual: u64::try_from(active_total).unwrap_or(u64::MAX),
                limit: u64::try_from(MAX_GLOBAL_ADMISSION_LIMIT).unwrap_or(50),
            });
        }
        if raw.active_browser_contexts.len() > raw.browser_context_limit {
            return Err(AutomationError::BoundExceeded {
                resource: "browser_context_limit",
                actual: u64::try_from(raw.active_browser_contexts.len()).unwrap_or(u64::MAX),
                limit: u64::try_from(raw.browser_context_limit).unwrap_or(u64::MAX),
            });
        }
        Ok(Self {
            global_limit: raw.global_limit,
            browser_context_limit: raw.browser_context_limit,
            active_agents: raw.active_agents,
            active_replay_workers: raw.active_replay_workers,
            active_probes: raw.active_probes,
            active_browser_contexts: raw.active_browser_contexts,
        })
    }
}

impl AdmissionPool {
    /// Construit un pool avec plafond global dans `1..=50` et limite de contextes navigateur.
    ///
    /// # Errors
    /// Retourne [`AutomationError::BoundExceeded`] si `global_limit` vaut `0` ou dépasse `50`.
    pub fn new(global_limit: usize, browser_context_limit: usize) -> Result<Self, AutomationError> {
        if global_limit == 0 || global_limit > MAX_GLOBAL_ADMISSION_LIMIT {
            return Err(AutomationError::BoundExceeded {
                resource: "global_admission_pool",
                actual: u64::try_from(global_limit).unwrap_or(u64::MAX),
                limit: u64::try_from(MAX_GLOBAL_ADMISSION_LIMIT).unwrap_or(50),
            });
        }
        Ok(Self {
            global_limit,
            browser_context_limit,
            active_agents: BTreeSet::new(),
            active_replay_workers: BTreeSet::new(),
            active_probes: BTreeSet::new(),
            active_browser_contexts: BTreeSet::new(),
        })
    }

    /// Plafond global configuré.
    #[must_use]
    pub const fn global_limit(&self) -> usize {
        self.global_limit
    }

    /// Nombre total d'unités actives (agents + workers de replay + probes).
    #[must_use]
    pub fn active_units(&self) -> usize {
        self.active_agents.len() + self.active_replay_workers.len() + self.active_probes.len()
    }

    /// Nombre d'invocations agentes actives.
    #[must_use]
    pub fn active_agents(&self) -> usize {
        self.active_agents.len()
    }

    /// Nombre de workers de replay actifs.
    #[must_use]
    pub fn active_replay_workers(&self) -> usize {
        self.active_replay_workers.len()
    }

    /// Nombre de sondes fournisseur actives.
    #[must_use]
    pub fn active_probes(&self) -> usize {
        self.active_probes.len()
    }

    /// Nombre de contextes navigateur réservés.
    #[must_use]
    pub fn active_browser_contexts(&self) -> usize {
        self.active_browser_contexts.len()
    }

    /// Admet une nouvelle unité si la capacité globale le permet.
    ///
    /// # Errors
    /// Retourne [`AutomationError::PoolExhausted`] si le plafond global est atteint, ou
    /// [`AutomationError::ContractViolation`] si l'identifiant est déjà actif.
    pub fn acquire(&mut self, kind: AdmissionUnitKind, id: &str) -> Result<(), AutomationError> {
        if self.active_units() >= self.global_limit {
            return Err(AutomationError::PoolExhausted {
                reason: format!(
                    "pool global saturé ({}/{})",
                    self.active_units(),
                    self.global_limit
                ),
            });
        }
        let target = match kind {
            AdmissionUnitKind::AgentInvocation => &mut self.active_agents,
            AdmissionUnitKind::ReplayWorker => &mut self.active_replay_workers,
            AdmissionUnitKind::ProviderProbe => &mut self.active_probes,
        };
        if !target.insert(id.to_owned()) {
            return Err(AutomationError::ContractViolation {
                reason: format!("unité `{id}` déjà active dans le pool"),
            });
        }
        Ok(())
    }

    /// Libère une unité active du pool.
    pub fn release(&mut self, kind: AdmissionUnitKind, id: &str) -> bool {
        match kind {
            AdmissionUnitKind::AgentInvocation => self.active_agents.remove(id),
            AdmissionUnitKind::ReplayWorker => self.active_replay_workers.remove(id),
            AdmissionUnitKind::ProviderProbe => self.active_probes.remove(id),
        }
    }

    /// Réserve un contexte navigateur distinct (`browser_context_limit`).
    ///
    /// # Errors
    /// Retourne [`AutomationError::PoolExhausted`] si la limite navigateur est atteinte.
    pub fn acquire_browser_context(&mut self, context_id: &str) -> Result<(), AutomationError> {
        if self.active_browser_contexts.len() >= self.browser_context_limit {
            return Err(AutomationError::PoolExhausted {
                reason: format!(
                    "limite de contextes navigateur atteinte ({}/{})",
                    self.active_browser_contexts.len(),
                    self.browser_context_limit
                ),
            });
        }
        if !self.active_browser_contexts.insert(context_id.to_owned()) {
            return Err(AutomationError::ContractViolation {
                reason: format!("contexte navigateur `{context_id}` déjà réservé"),
            });
        }
        Ok(())
    }

    /// Libère un contexte navigateur réservé.
    pub fn release_browser_context(&mut self, context_id: &str) -> bool {
        self.active_browser_contexts.remove(context_id)
    }

    /// Abaisse ou ajuste la limite globale en drainant sans révoquer les unités actives.
    ///
    /// # Errors
    /// Retourne [`AutomationError::BoundExceeded`] hors de `1..=50`.
    pub fn update_global_limit(&mut self, new_limit: usize) -> Result<(), AutomationError> {
        if new_limit == 0 || new_limit > MAX_GLOBAL_ADMISSION_LIMIT {
            return Err(AutomationError::BoundExceeded {
                resource: "global_admission_pool",
                actual: u64::try_from(new_limit).unwrap_or(u64::MAX),
                limit: u64::try_from(MAX_GLOBAL_ADMISSION_LIMIT).unwrap_or(50),
            });
        }
        self.global_limit = new_limit;
        Ok(())
    }
}

/// Calcule l'intersection ordonnée entre les permissions d'apprentissage et le mandat courant
/// (`REQ-AUTO-008`).
#[must_use]
pub fn intersect_grants(
    learned_grants: &[String],
    current_mandate_grants: &[String],
) -> Vec<String> {
    let mandate: BTreeSet<&str> = current_mandate_grants.iter().map(String::as_str).collect();
    let mut allowed: BTreeSet<String> = BTreeSet::new();
    for grant in learned_grants {
        if mandate.contains(grant.as_str()) {
            let _ = allowed.insert(grant.clone());
        }
    }
    allowed.into_iter().collect()
}

/// Vérifie qu'une action requérant `required_grants` reste strictement dans l'intersection
/// entre la procédure apprise et le mandat courant (`REQ-AUTO-008`).
///
/// # Errors
/// Retourne [`AutomationError::PermissionDenied`] si un grant requis sort du mandat actuel ou
/// tente un élargissement.
pub fn authorize_action_grants(
    required_grants: &[String],
    learned_grants: &[String],
    current_mandate_grants: &[String],
) -> Result<Vec<String>, AutomationError> {
    let intersection = intersect_grants(learned_grants, current_mandate_grants);
    let effective: BTreeSet<&str> = intersection.iter().map(String::as_str).collect();
    let mut granted = Vec::with_capacity(required_grants.len());
    for req in required_grants {
        if !effective.contains(req.as_str()) {
            return Err(AutomationError::PermissionDenied {
                reason: format!(
                    "droit `{req}` absent de l'intersection mandat courant / procédure"
                ),
            });
        }
        granted.push(req.clone());
    }
    Ok(granted)
}

/// Exécute un bloc `for_each` v1.2 de manière purement mécanique sous `ModelPolicy::Forbidden`
/// (`INV-059`, `INV-060`, `workflow-data-iteration.md`) avec contrôle fail-closed sur
/// [`builtin_replay_capabilities`].
///
/// # Errors
/// Retourne [`AutomationError`] en cas de mode/politique incompatible, d'opération non qualifiée,
/// de dépassement de borne (`max_items`, `max_bytes`, `max_steps`, `max_concurrent_workers`),
/// de cible manquante/ambiguë/dérivante, de postcondition métier fausse ou d'effet externe inconnu.
pub fn execute_for_each_replay<A: ReplayActionPort, P: ModelCallPort>(
    definition: &Definition,
    items: &[Value],
    budget: &ReplayExecutionBudget,
    action_port: &mut A,
    gate: &mut ModelDispatchGate<'_, P>,
    effect_barrier: &mut EffectBarrierRegistry,
) -> Result<ForEachExecutionResult, AutomationError> {
    let caps = builtin_replay_capabilities();
    execute_for_each_replay_with_capabilities(
        definition,
        items,
        budget,
        action_port,
        gate,
        effect_barrier,
        &caps,
    )
}

/// Variante de [`execute_for_each_replay`] acceptant un registre explicite de capacités qualifiées.
///
/// # Errors
/// Retourne [`AutomationError`] si le mode/politique diverge, si une opération manque du registre
/// `capabilities` (fail-closed) ou si une borne/contrat échoue.
pub fn execute_for_each_replay_with_capabilities<A: ReplayActionPort, P: ModelCallPort>(
    definition: &Definition,
    items: &[Value],
    budget: &ReplayExecutionBudget,
    action_port: &mut A,
    gate: &mut ModelDispatchGate<'_, P>,
    effect_barrier: &mut EffectBarrierRegistry,
    capabilities: &[OperationCapability],
) -> Result<ForEachExecutionResult, AutomationError> {
    if definition.profile() != Profile::V1_2 {
        return Err(AutomationError::ModePolicyMismatch {
            reason: "l'itération for_each exige le profil unleash.workflow.v1.2".to_owned(),
        });
    }
    if !contains_for_each(definition.body()) {
        return Err(AutomationError::ModePolicyMismatch {
            reason: "le workflow de replay doit contenir au moins un nœud for_each".to_owned(),
        });
    }
    execute_mechanical_replay_with_capabilities(
        definition,
        items,
        budget,
        action_port,
        gate,
        effect_barrier,
        capabilities,
    )
}

fn preflight_mechanical_replay<P: ModelCallPort>(
    definition: &Definition,
    items: &[Value],
    context: &ReplayExecutionContext<'_>,
    budget: &ReplayExecutionBudget,
    gate: &ModelDispatchGate<'_, P>,
    effect_barrier: &EffectBarrierRegistry,
    capabilities: &[OperationCapability],
) -> Result<u64, AutomationError> {
    if !matches!(definition.profile(), Profile::V1_1 | Profile::V1_2) {
        return Err(AutomationError::ModePolicyMismatch {
            reason: "le replay mécanique exige le profil unleash.workflow.v1.1 ou v1.2".to_owned(),
        });
    }
    if gate.policy() != ModelPolicy::Forbidden || gate.mode() != ExecutionMode::DeterministicReplay
    {
        return Err(AutomationError::ModePolicyMismatch {
            reason: "execute_mechanical_replay exige un gate forbidden en mode replay".to_owned(),
        });
    }
    let max_template_items_usize = usize::try_from(MAX_TEMPLATE_ITEMS).unwrap_or(10_000);
    if budget.max_concurrent_workers == 0
        || budget.max_concurrent_workers > MAX_GLOBAL_ADMISSION_LIMIT
    {
        return Err(AutomationError::BoundExceeded {
            resource: "replay_max_concurrent_workers",
            actual: u64::try_from(budget.max_concurrent_workers).unwrap_or(u64::MAX),
            limit: u64::try_from(MAX_GLOBAL_ADMISSION_LIMIT).unwrap_or(50),
        });
    }
    if budget.max_items == 0 || budget.max_items > max_template_items_usize {
        return Err(AutomationError::BoundExceeded {
            resource: "replay_max_items",
            actual: u64::try_from(budget.max_items).unwrap_or(u64::MAX),
            limit: u64::from(MAX_TEMPLATE_ITEMS),
        });
    }
    validate_workflow_for_mode(definition, ExecutionMode::DeterministicReplay, capabilities)?;

    let step_limit = budget
        .max_steps
        .min(definition.budget().max_step_activations().get());
    let pinned_root = context.pinned_inputs.cloned().map(Value::Object);
    let _preflight_steps = precheck_replay_bounds(
        definition.body(),
        items,
        pinned_root.as_ref(),
        context.has_automation_rows,
        budget,
        step_limit,
    )?;
    check_items_byte_budget(items, budget.max_bytes)?;

    // Pré-contrôle strict (`REQ-AUTO-011`, R1) : tout effet du workflow encore
    // `Dispatching`/`InFlight`/`OutcomeUnknown`/`CancelRequested` (item, feuille composite ou
    // hook `after_batch`) bloque immédiatement avant la moindre invocation externe.
    let wf_prefix = format!("{}:", definition.workflow_id().as_str());
    for (effect_key, state) in &effect_barrier.effects {
        if effect_key.starts_with(&wf_prefix)
            && matches!(
                state,
                ActionState::Dispatching
                    | ActionState::InFlight
                    | ActionState::OutcomeUnknown
                    | ActionState::CancelRequested
            )
        {
            return Err(AutomationError::UnresolvedEffect {
                effect_key: effect_barrier.preferred_reconcile_key(effect_key),
            });
        }
    }
    Ok(step_limit)
}

/// Exécute une procédure mécanique (`v1.1` ou `v1.2`) avec ou sans nœud `for_each`,
/// sous `ModelPolicy::Forbidden`, barrière `EffectBarrierRegistry` et capacités qualifiées.
///
/// # Errors
/// Retourne [`AutomationError`] si le mode/politique diverge, si une opération manque du registre
/// `capabilities` (fail-closed) ou si une borne/contrat échoue.
pub fn execute_mechanical_replay_with_capabilities<A: ReplayActionPort, P: ModelCallPort>(
    definition: &Definition,
    items: &[Value],
    budget: &ReplayExecutionBudget,
    action_port: &mut A,
    gate: &mut ModelDispatchGate<'_, P>,
    effect_barrier: &mut EffectBarrierRegistry,
    capabilities: &[OperationCapability],
) -> Result<ForEachExecutionResult, AutomationError> {
    execute_mechanical_replay_with_inputs(
        definition,
        items,
        None,
        budget,
        action_port,
        gate,
        effect_barrier,
        capabilities,
    )
}

/// Variante de [`execute_mechanical_replay_with_capabilities`] recevant les entrées épinglées
/// (`CreateRun.inputs`) afin que les gardes `choice`/`repeat`/`completion` puissent évaluer
/// `/input/<champ>` en plus de `/input/rows`.
///
/// # Errors
/// Identiques à [`execute_mechanical_replay_with_capabilities`].
#[expect(
    clippy::too_many_arguments,
    reason = "Point d'entrée explicite du moteur mécanique avec entrées épinglées"
)]
pub fn execute_mechanical_replay_with_inputs<A: ReplayActionPort, P: ModelCallPort>(
    definition: &Definition,
    items: &[Value],
    pinned_inputs: Option<&serde_json::Map<String, Value>>,
    budget: &ReplayExecutionBudget,
    action_port: &mut A,
    gate: &mut ModelDispatchGate<'_, P>,
    effect_barrier: &mut EffectBarrierRegistry,
    capabilities: &[OperationCapability],
) -> Result<ForEachExecutionResult, AutomationError> {
    let context = ReplayExecutionContext {
        pinned_inputs,
        admitted_facts: None,
        automation_data_revision_ref: None,
        automation_data_digest: None,
        has_automation_rows: false,
    };
    execute_mechanical_replay_with_context(
        definition,
        items,
        &context,
        budget,
        action_port,
        gate,
        effect_barrier,
        capabilities,
    )
}

/// Exécute une procédure mécanique (`v1.1` ou `v1.2`) avec contexte complet (entrées épinglées,
/// faits admis résolus sans mutation d'entrées, et référence de révision de données CSV).
///
/// # Errors
/// Identiques à [`execute_mechanical_replay_with_capabilities`], plus
/// [`AutomationError::IntermediateGuardUnknown`] si une garde `choice`/`repeat` manque de preuve.
#[expect(
    clippy::too_many_arguments,
    reason = "Point d'entrée explicite du moteur mécanique avec contexte complet"
)]
pub fn execute_mechanical_replay_with_context<A: ReplayActionPort, P: ModelCallPort>(
    definition: &Definition,
    items: &[Value],
    context: &ReplayExecutionContext<'_>,
    budget: &ReplayExecutionBudget,
    action_port: &mut A,
    gate: &mut ModelDispatchGate<'_, P>,
    effect_barrier: &mut EffectBarrierRegistry,
    capabilities: &[OperationCapability],
) -> Result<ForEachExecutionResult, AutomationError> {
    let step_limit = preflight_mechanical_replay(
        definition,
        items,
        context,
        budget,
        gate,
        effect_barrier,
        capabilities,
    )?;

    let mut ctx = ReplayAstContext {
        workflow_id: definition.workflow_id().as_str(),
        top_items: items,
        top_items_value: Value::Array(items.to_vec()),
        pinned_inputs_value: context.pinned_inputs.cloned().map(Value::Object),
        admitted_facts_value: context.admitted_facts.cloned().map(Value::Object),
        automation_data_revision_ref: context.automation_data_revision_ref,
        automation_data_digest: context.automation_data_digest,
        has_automation_rows: context.has_automation_rows,
        budget,
        step_limit,
        steps_used: 0,
        action_port,
        effect_barrier,
        item_scopes: BTreeMap::new(),
        results: BTreeMap::new(),
        total_items: 0,
        total_completed: 0,
        all_items_completed: true,
        batches: Vec::new(),
        is_root_for_each: matches!(definition.body().kind(), NodeKind::ForEach(_)),
        active_branch_loops: Vec::new(),
        stopped_loops: Vec::new(),
    };

    ctx.execute_node(definition.body(), &ExecutionFrame::Root)?;
    ctx.action_port.on_body_closed_results(&ctx.results);
    evaluate_completion_guard(definition, &ctx)?;

    Ok(ForEachExecutionResult {
        item_count: ctx.total_items,
        completed_count: ctx.total_completed,
        batch_count: ctx.batches.len(),
        all_items_completed: ctx.all_items_completed && ctx.total_completed == ctx.total_items,
        batches: ctx.batches,
        model_dispatch_count: gate.dispatch_count(),
        model_denied_attempt_count: gate.denied_attempt_count(),
        stopped_loops: ctx.stopped_loops,
    })
}

fn evaluate_completion_guard<A: ReplayActionPort>(
    definition: &Definition,
    ctx: &ReplayAstContext<'_, A>,
) -> Result<(), AutomationError> {
    match evaluate_guard(definition.success_when(), &|path| ctx.read_projection(path)) {
        Ok(GuardTruth::True) => Ok(()),
        Ok(GuardTruth::False) => Err(AutomationError::DoneNotMet {
            reason: format!(
                "garde de complétion non satisfaite pour `{}`",
                definition.workflow_id().as_str()
            ),
        }),
        Ok(GuardTruth::Unknown) => Err(AutomationError::GuardUnknown {
            reason: format!(
                "garde de complétion indéterminée pour `{}`",
                definition.workflow_id().as_str()
            ),
        }),
        Err(err) => Err(AutomationError::ContractViolation {
            reason: err.to_string(),
        }),
    }
}

fn contains_for_each(node: &Node) -> bool {
    node.walk()
        .any(|candidate| matches!(candidate.kind(), NodeKind::ForEach(_)))
}

fn precheck_replay_bounds(
    node: &Node,
    items: &[Value],
    pinned_inputs: Option<&Value>,
    has_automation_rows: bool,
    budget: &ReplayExecutionBudget,
    step_limit: u64,
) -> Result<u64, AutomationError> {
    let required = estimate_node_steps(
        node,
        items,
        pinned_inputs,
        has_automation_rows,
        budget,
        true,
        false,
    )?;
    // Hors itération de données, la borne d’une route conditionnelle
    // n’est pas sa consommation. account_step débite chaque activation (FIAB-1265).
    let dynamic = !contains_for_each(node)
        && node.walk().any(|part| match part.kind() {
            NodeKind::Choice(_) | NodeKind::Repeat(_) => true,
            NodeKind::Parallel(par) => matches!(par.join(), Join::AnySuccess | Join::Quorum),
            _ => false,
        });
    if required > step_limit && !dynamic {
        return Err(AutomationError::BoundExceeded {
            resource: "step_activations",
            actual: required,
            limit: step_limit,
        });
    }
    Ok(required)
}

fn resolve_input_collection_for_preflight<'a>(
    path: &ProjectionPath,
    items: &'a [Value],
    pinned_inputs: Option<&'a Value>,
    has_automation_rows: bool,
) -> Option<Result<&'a [Value], AutomationError>> {
    if path.as_str() == "/input/rows" && has_automation_rows {
        return Some(Ok(items));
    }
    if let Some(root) = pinned_inputs {
        let suffix = path
            .as_str()
            .strip_prefix("/input")
            .unwrap_or("")
            .trim_start_matches('/');
        let target = if suffix.is_empty() {
            Some(root)
        } else {
            resolve_json_pointer(root, suffix)
        };
        return match target {
            Some(Value::Array(arr)) => Some(Ok(arr.as_slice())),
            Some(_) => Some(Err(AutomationError::InputInvalid {
                message: format!(
                    "le chemin `{}` d'un bloc for_each doit désigner un tableau JSON",
                    path.as_str()
                ),
            })),
            None => None,
        };
    }
    Some(Ok(items))
}

fn estimate_for_each_steps(
    fe: &ForEachNode,
    items: &[Value],
    pinned_inputs: Option<&Value>,
    has_automation_rows: bool,
    budget: &ReplayExecutionBudget,
    in_conditional_branch: bool,
) -> Result<u64, AutomationError> {
    let resolved_slice = match resolve_input_collection_for_preflight(
        fe.items_path(),
        items,
        pinned_inputs,
        has_automation_rows,
    ) {
        Some(Ok(slice)) => slice,
        Some(Err(err)) => return Err(err),
        None if in_conditional_branch => return Ok(1),
        None => {
            return Err(AutomationError::InputInvalid {
                message: format!(
                    "collection introuvable au chemin `{}`",
                    fe.items_path().as_str()
                ),
            });
        }
    };
    let ast_max_items = usize::try_from(fe.max_items().get()).unwrap_or(usize::MAX);
    let effective_max_items = budget.max_items.min(ast_max_items);
    if resolved_slice.len() > effective_max_items {
        return Err(AutomationError::BoundExceeded {
            resource: "for_each_items",
            actual: u64::try_from(resolved_slice.len()).unwrap_or(u64::MAX),
            limit: u64::try_from(effective_max_items).unwrap_or(u64::MAX),
        });
    }
    check_items_byte_budget(resolved_slice, budget.max_bytes)?;
    let body_bound =
        compute_activation_bound(fe.body()).map_err(|err| AutomationError::ContractViolation {
            reason: err.to_string(),
        })?;
    let after_bound = match fe.after_batch() {
        Some(after) => {
            compute_activation_bound(after).map_err(|err| AutomationError::ContractViolation {
                reason: err.to_string(),
            })?
        }
        None => 0,
    };
    let actual_items_u64 = u64::try_from(resolved_slice.len()).unwrap_or(u64::MAX);
    let planned_batches = if resolved_slice.is_empty() {
        0
    } else {
        actual_items_u64.div_ceil(fe.batch_size().get())
    };
    Ok(1_u64
        .saturating_add(actual_items_u64.saturating_mul(body_bound))
        .saturating_add(planned_batches.saturating_mul(after_bound)))
}

fn estimate_node_steps(
    node: &Node,
    items: &[Value],
    pinned_inputs: Option<&Value>,
    has_automation_rows: bool,
    budget: &ReplayExecutionBudget,
    is_root_input_scope: bool,
    in_conditional_branch: bool,
) -> Result<u64, AutomationError> {
    match node.kind() {
        NodeKind::Action(action) => Ok(action.max_attempts().get()),
        NodeKind::Fail(_) | NodeKind::Task(_) => Ok(1),
        NodeKind::Sequence(seq) => {
            let mut total = 1_u64;
            for child in seq.steps() {
                total = total.saturating_add(estimate_node_steps(
                    child,
                    items,
                    pinned_inputs,
                    has_automation_rows,
                    budget,
                    is_root_input_scope,
                    in_conditional_branch,
                )?);
            }
            Ok(total)
        }
        NodeKind::Parallel(par) => {
            let mut total = 1_u64;
            for branch in par.branches() {
                total = total.saturating_add(estimate_node_steps(
                    branch,
                    items,
                    pinned_inputs,
                    has_automation_rows,
                    budget,
                    is_root_input_scope,
                    in_conditional_branch,
                )?);
            }
            Ok(total)
        }
        NodeKind::Choice(choice) => {
            let mut max_branch = estimate_node_steps(
                choice.otherwise(),
                items,
                pinned_inputs,
                has_automation_rows,
                budget,
                is_root_input_scope,
                true,
            )?;
            for case in choice.cases() {
                max_branch = max_branch.max(estimate_node_steps(
                    case.then(),
                    items,
                    pinned_inputs,
                    has_automation_rows,
                    budget,
                    is_root_input_scope,
                    true,
                )?);
            }
            Ok(1_u64.saturating_add(max_branch))
        }
        NodeKind::Repeat(repeat) => {
            let body_steps = estimate_node_steps(
                repeat.body(),
                items,
                pinned_inputs,
                has_automation_rows,
                budget,
                is_root_input_scope,
                in_conditional_branch,
            )?;
            Ok(1_u64.saturating_add(repeat.max_iterations().get().saturating_mul(body_steps)))
        }
        NodeKind::ForEach(fe) => {
            if is_root_input_scope && fe.items_path().root() == Root::Input {
                estimate_for_each_steps(
                    fe,
                    items,
                    pinned_inputs,
                    has_automation_rows,
                    budget,
                    in_conditional_branch,
                )
            } else {
                Ok(1)
            }
        }
    }
}

#[derive(Clone)]
enum ExecutionFrame {
    Root,
    Item {
        item_index: usize,
        item: Value,
        item_digest: Sha256Digest,
        occurrence: usize,
        nested_suffix: String,
        iteration_vector: Vec<u32>,
    },
    AfterBatch {
        input_digest: Sha256Digest,
        summary: BatchSummary,
        is_composite_after: bool,
        nested_suffix: String,
        iteration_vector: Vec<u32>,
    },
}

impl ExecutionFrame {
    fn iteration_vector(&self) -> &[u32] {
        match self {
            Self::Root => &[],
            Self::Item {
                iteration_vector, ..
            }
            | Self::AfterBatch {
                iteration_vector, ..
            } => iteration_vector.as_slice(),
        }
    }

    fn with_repeat_iter(&self, iter: u64) -> Self {
        let suffix_part = format!("@r{iter}");
        let mut next_vec = self.iteration_vector().to_vec();
        next_vec.push(u32::try_from(iter).unwrap_or(u32::MAX));
        match self {
            Self::Root => Self::Item {
                item_index: 0,
                item: Value::Null,
                item_digest: Sha256Digest::from_bytes(b"root"),
                occurrence: 0,
                nested_suffix: suffix_part,
                iteration_vector: next_vec,
            },
            Self::Item {
                item_index,
                item,
                item_digest,
                occurrence,
                nested_suffix,
                ..
            } => Self::Item {
                item_index: *item_index,
                item: item.clone(),
                item_digest: *item_digest,
                occurrence: *occurrence,
                nested_suffix: format!("{nested_suffix}{suffix_part}"),
                iteration_vector: next_vec,
            },
            Self::AfterBatch {
                input_digest,
                summary,
                is_composite_after,
                nested_suffix,
                ..
            } => Self::AfterBatch {
                input_digest: *input_digest,
                summary: summary.clone(),
                is_composite_after: *is_composite_after,
                nested_suffix: format!("{nested_suffix}{suffix_part}"),
                iteration_vector: next_vec,
            },
        }
    }

    fn nested_parent_suffix(&self) -> String {
        match self {
            Self::Root => String::new(),
            Self::Item {
                item_digest,
                occurrence,
                nested_suffix,
                ..
            } => format!("@parent:{item_digest}:{occurrence}{nested_suffix}"),
            Self::AfterBatch {
                input_digest,
                nested_suffix,
                ..
            } => format!("@after:{input_digest}{nested_suffix}"),
        }
    }

    fn activation_scope_label(&self) -> String {
        match self {
            Self::Root => "root".to_owned(),
            Self::Item {
                item_index,
                item_digest,
                occurrence,
                nested_suffix,
                ..
            } => format!("item:{item_index}:{item_digest}:{occurrence}{nested_suffix}"),
            Self::AfterBatch {
                summary,
                nested_suffix,
                ..
            } => format!(
                "after_batch:{}..{}{nested_suffix}",
                summary.start_index, summary.end_exclusive
            ),
        }
    }

    fn item_barrier_key(&self, wf_id: &str, leaf_id: &str) -> String {
        match self {
            Self::Root => format!("{wf_id}:{leaf_id}:root"),
            Self::Item {
                item_digest,
                occurrence,
                nested_suffix,
                ..
            } => format!("{wf_id}:{leaf_id}:{item_digest}:{occurrence}{nested_suffix}"),
            Self::AfterBatch {
                input_digest,
                nested_suffix,
                ..
            } => format!("{wf_id}:{leaf_id}:batch:{input_digest}{nested_suffix}"),
        }
    }
}

struct ForEachBatchContext<'a> {
    loop_id: &'a str,
    loop_activation_key: &'a str,
    data_revision_ref: &'a str,
    fe: &'a ForEachNode,
    parent_nested_suffix: &'a str,
    parent_iteration_vector: &'a [u32],
    batch_idx: usize,
    batch_size: usize,
    total_batches: usize,
    is_top_level: bool,
    baseline_results: &'a BTreeMap<String, Value>,
}

fn prepare_for_each_item_meta(
    loop_items: &[Value],
) -> Result<Vec<(Sha256Digest, usize)>, AutomationError> {
    let mut item_occurrences: BTreeMap<Sha256Digest, usize> = BTreeMap::new();
    let mut item_meta = Vec::with_capacity(loop_items.len());
    for item in loop_items {
        let item_digest = canonical_jcs_digest(item)?;
        let occ = {
            let entry = item_occurrences.entry(item_digest).or_insert(0);
            let cur = *entry;
            *entry += 1;
            cur
        };
        item_meta.push((item_digest, occ));
    }
    Ok(item_meta)
}

struct ReplayAstContext<'a, A: ReplayActionPort> {
    workflow_id: &'a str,
    top_items: &'a [Value],
    top_items_value: Value,
    pinned_inputs_value: Option<Value>,
    admitted_facts_value: Option<Value>,
    automation_data_revision_ref: Option<&'a str>,
    automation_data_digest: Option<Sha256Digest>,
    has_automation_rows: bool,
    budget: &'a ReplayExecutionBudget,
    step_limit: u64,
    steps_used: u64,
    action_port: &'a mut A,
    effect_barrier: &'a mut EffectBarrierRegistry,
    item_scopes: BTreeMap<String, Value>,
    results: BTreeMap<String, Value>,
    total_items: usize,
    total_completed: usize,
    all_items_completed: bool,
    batches: Vec<BatchSummary>,
    is_root_for_each: bool,
    active_branch_loops: Vec<Vec<String>>,
    stopped_loops: Vec<StoppedForEachLoop>,
}

impl<A: ReplayActionPort> ReplayAstContext<'_, A> {
    fn account_step(&mut self) -> Result<(), AutomationError> {
        let next = self.steps_used.saturating_add(1);
        if next > self.step_limit {
            return Err(AutomationError::BoundExceeded {
                resource: "step_activations",
                actual: next,
                limit: self.step_limit,
            });
        }
        self.steps_used = next;
        Ok(())
    }

    fn read_projection<'p>(&'p self, path: &ProjectionPath) -> ProjectionRead<'p> {
        let raw = path.as_str().strip_prefix('/').unwrap_or("");
        let (root_seg, suffix) = raw.split_once('/').unwrap_or((raw, ""));
        let base: Option<&Value> = match (path.root(), root_seg) {
            (Root::Input, "input") => {
                if let Some(inputs) = self.pinned_inputs_value.as_ref() {
                    if suffix.is_empty() {
                        return ProjectionRead::Present(inputs);
                    }
                    if let Some(val) = resolve_json_pointer(inputs, suffix) {
                        return ProjectionRead::Present(val);
                    }
                }
                if suffix == "rows" {
                    return ProjectionRead::Present(&self.top_items_value);
                }
                if let Some(sub) = suffix.strip_prefix("rows/") {
                    return resolve_json_pointer(&self.top_items_value, sub)
                        .map_or(ProjectionRead::Absent, ProjectionRead::Present);
                }
                if self.pinned_inputs_value.is_some() {
                    return ProjectionRead::Absent;
                }
                return ProjectionRead::Unknown;
            }
            (Root::Facts, "facts") => {
                if let Some(facts) = self.admitted_facts_value.as_ref() {
                    if suffix.is_empty() {
                        return ProjectionRead::Present(facts);
                    }
                    if let Some(val) = resolve_json_pointer(facts, suffix) {
                        return ProjectionRead::Present(val);
                    }
                }
                return ProjectionRead::Unknown;
            }
            (Root::Facts, _) => return ProjectionRead::Unknown,
            (Root::Items, "items") => {
                let (loop_id, rest) = suffix.split_once('/').unwrap_or((suffix, ""));
                let Some(scope_val) = self.item_scopes.get(loop_id) else {
                    return ProjectionRead::Absent;
                };
                if rest.is_empty() {
                    return ProjectionRead::Present(scope_val);
                }
                resolve_json_pointer(scope_val, rest)
            }
            (Root::Results, "results") => {
                let (node_id, rest) = suffix.split_once('/').unwrap_or((suffix, ""));
                let Some(res_val) = self.results.get(node_id) else {
                    return ProjectionRead::Absent;
                };
                if rest.is_empty() {
                    return ProjectionRead::Present(res_val);
                }
                resolve_json_pointer(res_val, rest)
            }
            _ => None,
        };
        base.map_or(ProjectionRead::Absent, ProjectionRead::Present)
    }

    fn execute_node(
        &mut self,
        node: &Node,
        frame: &ExecutionFrame,
    ) -> Result<Value, AutomationError> {
        let res = match node.kind() {
            NodeKind::Action(action) => self.execute_action_node(node.id().as_str(), action, frame),
            NodeKind::Sequence(seq) => (|| {
                self.account_step()?;
                self.action_port.on_block_entered(
                    node.id().as_str(),
                    "sequence",
                    frame.iteration_vector(),
                    1,
                )?;
                let mut last_out = Value::Null;
                for child in seq.steps() {
                    last_out = self.execute_node(child, frame)?;
                }
                let inner_outputs = last_out.get("outputs").cloned().unwrap_or(last_out);
                let val = serde_json::json!({"status": "succeeded", "outputs": inner_outputs});
                let _ = self
                    .results
                    .insert(node.id().as_str().to_owned(), val.clone());
                Ok(val)
            })(),
            NodeKind::Parallel(par) => self.execute_parallel_node(node.id().as_str(), par, frame),
            NodeKind::Choice(choice) => self.execute_choice_node(node.id().as_str(), choice, frame),
            NodeKind::Repeat(repeat) => self.execute_repeat_node(node.id().as_str(), repeat, frame),
            NodeKind::ForEach(fe) => self.execute_for_each_node(node.id().as_str(), fe, frame),
            NodeKind::Fail(fail) => {
                self.account_step()?;
                self.action_port.on_block_entered(
                    node.id().as_str(),
                    "fail",
                    frame.iteration_vector(),
                    1,
                )?;
                Err(AutomationError::ContractViolation {
                    reason: format!("{}: {}", fail.code(), fail.message().as_str()),
                })
            }
            NodeKind::Task(_) => Err(AutomationError::ModelCallsForbidden {
                kind: crate::engine::automation::ModelRequestKind::TextGeneration,
                caller: node.id().as_str().to_owned(),
            }),
        };
        let empty_root_for_each = matches!(node.kind(), NodeKind::ForEach(_))
            && matches!(frame, ExecutionFrame::Root)
            && self.is_root_for_each
            && res
                .as_ref()
                .ok()
                .and_then(|v| v.pointer("/outputs/item_count"))
                .and_then(Value::as_u64)
                == Some(0);
        if !empty_root_for_each {
            self.action_port
                .on_node_completed(node.id().as_str(), res.is_ok());
        }
        res
    }

    // Une décision ne se déduit que des entrées épinglées. Ni les faits arrivés après
    // le seuil, ni les résultats à reconstruire, ni la collection externe ne font foi.
    fn pinned_choice<'n>(&self, choice: &'n ChoiceNode) -> Option<&'n Node> {
        self.pinned_inputs_value.as_ref()?;
        let stable = std::cell::Cell::new(true);
        let selection = select_choice(choice, &|path| {
            if path.root() != Root::Input || path.as_str().split('/').nth(2) == Some("rows") {
                stable.set(false);
                return ProjectionRead::Unknown;
            }
            self.read_projection(path)
        })
        .ok()?;
        match selection {
            ChoiceSelection::Selected(node) if stable.get() => Some(node),
            _ => None,
        }
    }

    // Some(true) si toutes les actions du chemin sélectionné ont réussi, Some(false)
    // si aucune n'a commencé. Une branche partielle ou ambiguë garde le parcours normal.
    fn replay_branch_state(&self, node: &Node, frame: &ExecutionFrame) -> Option<bool> {
        match node.kind() {
            NodeKind::Action(_) => {
                let key = frame.item_barrier_key(self.workflow_id, node.id().as_str());
                match self.effect_barrier.state(&key) {
                    Some(ActionState::ObservedSuccess) => Some(true),
                    None => Some(false),
                    _ => None,
                }
            }
            NodeKind::Sequence(sequence) => {
                let mut steps = sequence.steps();
                let first = self.replay_branch_state(steps.next()?, frame)?;
                steps
                    .all(|child| self.replay_branch_state(child, frame) == Some(first))
                    .then_some(first)
            }
            NodeKind::Choice(choice) => {
                self.replay_branch_state(self.pinned_choice(choice)?, frame)
            }
            _ => None,
        }
    }

    // Pour le cas sans mémoire persistée de jointure, ne jamais ignorer une branche concurrente
    // avec un reçu, une séquence ou un refus explicite à restituer.
    fn dormant_choice(&self, choice: &ChoiceNode, frame: &ExecutionFrame) -> bool {
        let Some(case) = choice.cases().next() else {
            return false;
        };
        if choice.cases().len() != 1
            || !matches!(case.when(), crate::ast::Guard::Eq { path, .. } if path.root() == Root::Facts)
        {
            return false;
        }
        let Ok(ChoiceSelection::Selected(node)) =
            select_choice(choice, &|p| self.read_projection(p))
        else {
            return false;
        };
        matches!(node.kind(), NodeKind::Action(_))
            && [case.then(), choice.otherwise()]
                .iter()
                .all(|n| match n.kind() {
                    NodeKind::Action(_) => self.replay_branch_state(n, frame) == Some(false),
                    NodeKind::Fail(_) => true,
                    _ => false,
                })
    }

    fn replay_branches<'n>(
        &self,
        par: &'n ParallelNode,
        frame: &ExecutionFrame,
        threshold: usize,
    ) -> impl Iterator<Item = (usize, &'n Node)> + use<'n, A> {
        // Une branche compte une seule fois, même si sa séquence contient plusieurs actions.
        let mut confirmed = BTreeSet::new();
        let nested = par.branches().any(|b| {
            matches!(b.kind(), NodeKind::Sequence(_))
                && b.walk().any(|n| matches!(n.kind(), NodeKind::Choice(_)))
        });
        let replayable = par.branches().all(|branch| {
            if let NodeKind::Choice(choice) = branch.kind() {
                return !nested || self.dormant_choice(choice, frame);
            }
            if matches!(branch.kind(), NodeKind::Fail(_)) {
                return true;
            }
            let Some(done) = self.replay_branch_state(branch, frame) else {
                return false;
            };
            if done {
                let _ = confirmed.insert(branch.id().as_str());
            }
            true
        });
        let closed_by_actions = replayable && confirmed.len() == threshold;
        par.branches().enumerate().filter(move |(_, branch)| {
            !closed_by_actions
                || confirmed.contains(branch.id().as_str())
                || matches!(branch.kind(), NodeKind::Fail(_))
        })
    }

    fn try_replay_committed_parallel_join(
        &mut self,
        node_id: &str,
        join_activation_key: &str,
    ) -> Option<Value> {
        let committed = self
            .action_port
            .committed_parallel_join(join_activation_key)?;
        if let Some(parent_loops) = self.active_branch_loops.last_mut() {
            parent_loops.extend(committed.visited_loops.iter().cloned());
        }
        for stopped in &committed.stopped_loops {
            if !self
                .stopped_loops
                .iter()
                .any(|existing| existing.loop_id == stopped.loop_id)
            {
                self.stopped_loops.push(stopped.clone());
            }
        }
        let _ = self
            .results
            .insert(node_id.to_owned(), committed.output.clone());
        Some(committed.output)
    }

    const fn is_fatal_parallel_branch_error(err: &AutomationError) -> bool {
        matches!(
            err,
            AutomationError::UnresolvedEffect { .. }
                | AutomationError::BusinessPostconditionFailed {
                    locked_effect_key: Some(_),
                    ..
                }
                | AutomationError::HumanStepRequired { .. }
                | AutomationError::PermissionDenied { .. }
                | AutomationError::ModelCallsForbidden { .. }
                | AutomationError::IsolationUnavailable { .. }
                | AutomationError::BoundExceeded { .. }
                | AutomationError::ActivationBudgetExhausted { .. }
        )
    }

    fn push_stopped_branch_loops(
        node_id: &str,
        branch_id: &str,
        reason: &str,
        branch_loops: Vec<String>,
        candidate_stopped_loops: &mut Vec<StoppedForEachLoop>,
    ) {
        for loop_id in branch_loops {
            if !candidate_stopped_loops.iter().any(|s| s.loop_id == loop_id) {
                candidate_stopped_loops.push(StoppedForEachLoop {
                    loop_id,
                    parallel_node_id: node_id.to_owned(),
                    branch_id: branch_id.to_owned(),
                    reason: reason.to_owned(),
                });
            }
        }
    }

    fn record_losing_parallel_branch(
        node_id: &str,
        branch: &Node,
        err: &AutomationError,
        branch_loops: Vec<String>,
        branch_outputs: &mut serde_json::Map<String, Value>,
        candidate_stopped_loops: &mut Vec<StoppedForEachLoop>,
    ) {
        let code = match branch.kind() {
            NodeKind::Fail(fail) => fail.code().to_string(),
            _ => err.reason_code().to_string(),
        };
        let _ = branch_outputs.insert(
            branch.id().as_str().to_owned(),
            serde_json::json!({
                "status": "failed",
                "code": code,
                "outputs": {},
            }),
        );
        Self::push_stopped_branch_loops(
            node_id,
            branch.id().as_str(),
            &err.to_string(),
            branch_loops,
            candidate_stopped_loops,
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Engagement durable complet d'une jointure parallel satisfaite"
    )]
    fn commit_parallel_join_result(
        &mut self,
        join_activation_key: String,
        node_id: &str,
        frame: &ExecutionFrame,
        winning_branches: Vec<String>,
        join_visited_loops: Vec<String>,
        candidate_stopped_loops: Vec<StoppedForEachLoop>,
        branch_outputs: &serde_json::Map<String, Value>,
    ) -> Result<Value, AutomationError> {
        if let Some(parent_loops) = self.active_branch_loops.last_mut() {
            parent_loops.extend(join_visited_loops.iter().cloned());
        }
        if !candidate_stopped_loops.is_empty() {
            self.action_port
                .on_parallel_losing_branch_loops_stopped(&candidate_stopped_loops)?;
            for stopped in &candidate_stopped_loops {
                if !self
                    .stopped_loops
                    .iter()
                    .any(|existing| existing.loop_id == stopped.loop_id)
                {
                    self.stopped_loops.push(stopped.clone());
                }
            }
        }
        let val = serde_json::json!({
            "status": "succeeded",
            "outputs": { "branches": branch_outputs },
        });
        let decision = CommittedParallelJoin {
            join_activation_key,
            node_id: node_id.to_owned(),
            iteration_vector: frame.iteration_vector().to_vec(),
            winning_branches,
            visited_loops: join_visited_loops,
            stopped_loops: candidate_stopped_loops,
            output: val.clone(),
        };
        self.action_port.on_parallel_join_committed(&decision)?;
        let _ = self.results.insert(node_id.to_owned(), val.clone());
        Ok(val)
    }

    fn parallel_threshold(par: &ParallelNode) -> (usize, usize) {
        let total_branches = par.branches().len();
        let threshold = match par.join() {
            Join::All => total_branches,
            Join::AnySuccess => 1,
            Join::Quorum => par
                .required_successes()
                .and_then(|c| usize::try_from(c.get()).ok())
                .unwrap_or(1)
                .min(total_branches),
        };
        (total_branches, threshold)
    }

    fn new_unknown_effect_key(&self, pre_unknown: &BTreeSet<String>) -> Option<String> {
        self.effect_barrier
            .pending_unknown_keys()
            .into_iter()
            .find(|key| !pre_unknown.contains(key))
    }

    fn execute_parallel_node(
        &mut self,
        node_id: &str,
        par: &ParallelNode,
        frame: &ExecutionFrame,
    ) -> Result<Value, AutomationError> {
        self.account_step()?;
        self.action_port
            .on_block_entered(node_id, "parallel", frame.iteration_vector(), 1)?;
        let join_activation_key = format!("{node_id}@{}", frame.activation_scope_label());
        if let Some(output) = self.try_replay_committed_parallel_join(node_id, &join_activation_key)
        {
            return Ok(output);
        }
        let (total_branches, threshold) = Self::parallel_threshold(par);
        let pre_results = self.results.clone();
        let pre_unknown: BTreeSet<String> = self
            .effect_barrier
            .pending_unknown_keys()
            .into_iter()
            .collect();
        let mut branch_outputs = serde_json::Map::new();
        let mut winning_branches = Vec::new();
        let mut join_visited_loops = Vec::new();
        let mut candidate_stopped_loops = Vec::new();
        let mut successes = 0_usize;
        let mut first_err: Option<AutomationError> = None;
        let mut waiting = 0_usize;
        let mut first_wait = None;

        for (idx, branch) in self.replay_branches(par, frame, threshold) {
            self.results = pre_results.clone();
            self.active_branch_loops.push(Vec::new());
            let branch_res = self.execute_node(branch, frame);
            let branch_loops = self.active_branch_loops.pop().unwrap_or_default();
            match branch_res {
                Ok(out) => {
                    successes += 1;
                    winning_branches.push(branch.id().as_str().to_owned());
                    join_visited_loops.extend(branch_loops);
                    let _ = branch_outputs.insert(branch.id().as_str().to_owned(), out);
                    if successes >= threshold {
                        break;
                    }
                }
                Err(err) => {
                    if self.new_unknown_effect_key(&pre_unknown).is_some()
                        || Self::is_fatal_parallel_branch_error(&err)
                    {
                        self.results = pre_results;
                        return Err(err);
                    }
                    if matches!(err, AutomationError::IntermediateGuardUnknown { .. }) {
                        waiting += 1;
                        Self::push_stopped_branch_loops(
                            node_id,
                            branch.id().as_str(),
                            &format!(
                                "branche perdante arrêtée après réussite de la jointure `{node_id}`"
                            ),
                            branch_loops,
                            &mut candidate_stopped_loops,
                        );
                        first_wait.get_or_insert(err);
                    } else {
                        Self::record_losing_parallel_branch(
                            node_id,
                            branch,
                            &err,
                            branch_loops,
                            &mut branch_outputs,
                            &mut candidate_stopped_loops,
                        );
                        first_err.get_or_insert(err);
                    }
                    let remaining = total_branches.saturating_sub(idx + 1);
                    if successes + waiting + remaining < threshold {
                        break;
                    }
                }
            }
        }
        self.results = pre_results;
        if let Some(effect_key) = self.new_unknown_effect_key(&pre_unknown) {
            return Err(AutomationError::UnresolvedEffect { effect_key });
        }
        if successes < threshold {
            if successes + waiting >= threshold
                && let Some(pending) = first_wait
            {
                return Err(pending);
            }
            return Err(
                first_err.unwrap_or_else(|| AutomationError::ContractViolation {
                    reason: format!("jointure parallèle non satisfaite pour `{node_id}`"),
                }),
            );
        }
        self.commit_parallel_join_result(
            join_activation_key,
            node_id,
            frame,
            winning_branches,
            join_visited_loops,
            candidate_stopped_loops,
            &branch_outputs,
        )
    }

    fn execute_choice_node(
        &mut self,
        node_id: &str,
        choice: &ChoiceNode,
        frame: &ExecutionFrame,
    ) -> Result<Value, AutomationError> {
        self.account_step()?;
        self.action_port
            .on_block_entered(node_id, "choice", frame.iteration_vector(), 1)?;
        let selection =
            select_choice(choice, &|path| self.read_projection(path)).map_err(|err| {
                AutomationError::ContractViolation {
                    reason: err.to_string(),
                }
            })?;
        let branch = match selection {
            ChoiceSelection::Selected(node) => node,
            ChoiceSelection::Suspended => {
                return Err(AutomationError::IntermediateGuardUnknown {
                    node_id: node_id.to_owned(),
                    node_kind: "choice",
                    activation_scope: frame.activation_scope_label(),
                    reason: format!("garde choice indéterminée pour `{node_id}`"),
                });
            }
        };
        let out = self.execute_node(branch, frame)?;
        let _ = self.results.insert(node_id.to_owned(), out.clone());
        Ok(out)
    }

    fn execute_repeat_node(
        &mut self,
        node_id: &str,
        repeat: &RepeatNode,
        frame: &ExecutionFrame,
    ) -> Result<Value, AutomationError> {
        self.account_step()?;
        self.action_port
            .on_block_entered(node_id, "repeat", frame.iteration_vector(), 1)?;
        let max_iter = repeat.max_iterations().get();
        let baseline_results = self.results.clone();
        for iter in 0..max_iter {
            self.results = baseline_results.clone();
            let iter_frame = frame.with_repeat_iter(iter);
            let last_out = self.execute_node(repeat.body(), &iter_frame)?;
            match evaluate_guard(repeat.until(), &|path| self.read_projection(path)) {
                Ok(GuardTruth::True) => {
                    let inner_last = last_out.get("outputs").cloned().unwrap_or(last_out);
                    let out = serde_json::json!({
                        "status": "succeeded",
                        "outputs": {
                            "iterations": iter + 1,
                            "last_outputs": inner_last,
                        }
                    });
                    self.results = baseline_results;
                    let _ = self.results.insert(node_id.to_owned(), out.clone());
                    return Ok(out);
                }
                Ok(GuardTruth::False) => {}
                Ok(GuardTruth::Unknown) => {
                    return Err(AutomationError::IntermediateGuardUnknown {
                        node_id: node_id.to_owned(),
                        node_kind: "repeat",
                        activation_scope: iter_frame.activation_scope_label(),
                        reason: format!("garde repeat indéterminée pour `{node_id}`"),
                    });
                }
                Err(err) => {
                    return Err(AutomationError::ContractViolation {
                        reason: err.to_string(),
                    });
                }
            }
        }
        Err(AutomationError::LoopExhausted {
            node_id: node_id.to_owned(),
            max_iterations: max_iter,
        })
    }

    fn resolve_for_each_items(
        &self,
        loop_activation_key: &str,
        fe: &ForEachNode,
    ) -> Result<(Vec<Value>, bool, String, Sha256Digest), AutomationError> {
        let path = fe.items_path();
        if path.root() == Root::Input {
            if path.as_str() == "/input/rows" && self.has_automation_rows {
                let arr = self.top_items.to_vec();
                let digest = match self.automation_data_digest {
                    Some(d) => d,
                    None => canonical_jcs_digest(&Value::Array(arr.clone()))?,
                };
                let rev_ref = self.automation_data_revision_ref.map_or_else(
                    || format!("data_revision:{}", digest.as_prefixed_str()),
                    ToOwned::to_owned,
                );
                return Ok((arr, self.item_scopes.is_empty(), rev_ref, digest));
            }
            if self.pinned_inputs_value.is_some() {
                match self.read_projection(path) {
                    ProjectionRead::Present(Value::Array(arr)) => {
                        let cloned = arr.clone();
                        let digest = canonical_jcs_digest(&Value::Array(cloned.clone()))?;
                        let rev_ref = format!(
                            "pinned_input:{}:{}",
                            path.as_str(),
                            digest.as_prefixed_str()
                        );
                        return Ok((cloned, self.item_scopes.is_empty(), rev_ref, digest));
                    }
                    ProjectionRead::Present(_) => {
                        return Err(AutomationError::InputInvalid {
                            message: format!(
                                "le chemin `{}` d'un bloc for_each doit désigner un tableau JSON",
                                path.as_str()
                            ),
                        });
                    }
                    ProjectionRead::Absent | ProjectionRead::Unknown => {
                        return Err(AutomationError::InputInvalid {
                            message: format!(
                                "collection introuvable au chemin `{}`",
                                path.as_str()
                            ),
                        });
                    }
                }
            }
            let arr = self.top_items.to_vec();
            let digest = canonical_jcs_digest(&Value::Array(arr.clone()))?;
            let rev_ref = self.automation_data_revision_ref.map_or_else(
                || {
                    format!(
                        "pinned_input:{}:{}",
                        path.as_str(),
                        digest.as_prefixed_str()
                    )
                },
                ToOwned::to_owned,
            );
            return Ok((arr, self.item_scopes.is_empty(), rev_ref, digest));
        }
        match self.read_projection(path) {
            ProjectionRead::Present(Value::Array(arr)) => {
                let cloned = arr.clone();
                let digest = canonical_jcs_digest(&Value::Array(cloned.clone()))?;
                let rev_ref = format!(
                    "derived_collection:{loop_activation_key}:{}",
                    digest.as_prefixed_str()
                );
                Ok((cloned, false, rev_ref, digest))
            }
            ProjectionRead::Present(_) => Err(AutomationError::InputInvalid {
                message: format!(
                    "le chemin `{}` d'un bloc for_each doit désigner un tableau JSON",
                    path.as_str()
                ),
            }),
            ProjectionRead::Absent | ProjectionRead::Unknown => {
                Err(AutomationError::InputInvalid {
                    message: format!("collection introuvable au chemin `{}`", path.as_str()),
                })
            }
        }
    }

    fn build_for_each_result_value(
        item_count: usize,
        completed_count: usize,
        batch_count: usize,
        all_items_completed: bool,
        item_results_ref: Option<String>,
    ) -> Value {
        let mut outputs = serde_json::json!({
            "item_count": item_count,
            "completed_count": completed_count,
            "batch_count": batch_count,
            "all_items_completed": all_items_completed,
        });
        if let Some(r) = item_results_ref
            && let Some(obj) = outputs.as_object_mut()
        {
            let _ = obj.insert("item_results_ref".to_owned(), Value::String(r));
        }
        serde_json::json!({
            "status": "succeeded",
            "outputs": outputs,
        })
    }

    fn execute_for_each_node(
        &mut self,
        loop_id: &str,
        fe: &ForEachNode,
        outer_frame: &ExecutionFrame,
    ) -> Result<Value, AutomationError> {
        let parent_nested_suffix = outer_frame.nested_parent_suffix();
        let loop_activation_key = if parent_nested_suffix.is_empty() {
            loop_id.to_owned()
        } else {
            format!("{loop_id}{parent_nested_suffix}")
        };
        self.account_step()?;
        self.action_port.on_block_entered(
            loop_id,
            "for_each",
            outer_frame.iteration_vector(),
            1,
        )?;
        let (loop_items, is_top_level, data_revision_ref, collection_digest) =
            self.resolve_for_each_items(&loop_activation_key, fe)?;
        let ast_max_items = usize::try_from(fe.max_items().get()).unwrap_or(usize::MAX);
        let effective_max = self.budget.max_items.min(ast_max_items);
        if loop_items.len() > effective_max {
            return Err(AutomationError::BoundExceeded {
                resource: "for_each_items",
                actual: u64::try_from(loop_items.len()).unwrap_or(u64::MAX),
                limit: u64::try_from(effective_max).unwrap_or(u64::MAX),
            });
        }
        check_items_byte_budget(&loop_items, self.budget.max_bytes)?;
        self.action_port.on_for_each_loop_started(
            &loop_activation_key,
            &collection_digest.as_prefixed_str(),
            loop_items.len(),
            &data_revision_ref,
        )?;
        if let Some(active_loops) = self.active_branch_loops.last_mut()
            && !active_loops.contains(&loop_activation_key)
        {
            active_loops.push(loop_activation_key.clone());
        }
        if is_top_level {
            self.total_items = self.total_items.saturating_add(loop_items.len());
        }
        if loop_items.is_empty() {
            let final_ref = self.action_port.on_for_each_loop_completed(
                &loop_activation_key,
                &data_revision_ref,
                &[],
            )?;
            let val = Self::build_for_each_result_value(0, 0, 0, true, final_ref);
            let _ = self.results.insert(loop_id.to_owned(), val.clone());
            return Ok(val);
        }

        let item_meta = prepare_for_each_item_meta(&loop_items)?;
        let batch_size = usize::try_from(fe.batch_size().get()).unwrap_or(1);
        let total_batches = loop_items.len().div_ceil(batch_size);
        let mut loop_completed = 0_usize;
        let mut all_loop_results = Vec::with_capacity(loop_items.len());
        let baseline_results = self.results.clone();

        for (batch_idx, (chunk, meta_chunk)) in loop_items
            .chunks(batch_size)
            .zip(item_meta.chunks(batch_size))
            .enumerate()
        {
            let ctx = ForEachBatchContext {
                loop_id,
                loop_activation_key: &loop_activation_key,
                data_revision_ref: &data_revision_ref,
                fe,
                parent_nested_suffix: &parent_nested_suffix,
                parent_iteration_vector: outer_frame.iteration_vector(),
                batch_idx,
                batch_size,
                total_batches,
                is_top_level,
                baseline_results: &baseline_results,
            };
            let (summary, batch_entries) = self.execute_for_each_batch(&ctx, chunk, meta_chunk)?;
            all_loop_results.extend(batch_entries);
            loop_completed += chunk.len();
            // Count the same collection as total_items and total_completed,
            // even when a sequence or choice wraps the outer loop.
            if is_top_level {
                self.batches.push(summary);
            }
        }

        self.results = baseline_results;
        let all_loop_ok = loop_completed == loop_items.len();
        if is_top_level {
            self.all_items_completed &= all_loop_ok;
        }
        let final_ref = self.action_port.on_for_each_loop_completed(
            &loop_activation_key,
            &data_revision_ref,
            &all_loop_results,
        )?;
        let val = Self::build_for_each_result_value(
            loop_items.len(),
            loop_completed,
            total_batches,
            all_loop_ok,
            final_ref,
        );
        let _ = self.results.insert(loop_id.to_owned(), val.clone());
        Ok(val)
    }

    fn execute_after_batch_node(
        &mut self,
        ctx: &ForEachBatchContext<'_>,
        after_node: &Node,
        summary: &BatchSummary,
        inputs: &[Sha256Digest],
    ) -> Result<(), AutomationError> {
        self.action_port.checkpoint_poll()?;
        self.results = ctx.baseline_results.clone();
        let mut batch_scope = serde_json::json!({
            "start_index": summary.start_index,
            "end_exclusive": summary.end_exclusive,
            "completed_count": summary.completed_count,
            "is_last": summary.is_last,
            "item_results_digest": summary.item_results_digest.as_prefixed_str(),
        });
        if let Some(ref r) = summary.item_results_ref
            && let Some(obj) = batch_scope.as_object_mut()
        {
            let _ = obj.insert("item_results_ref".to_owned(), Value::String(r.clone()));
        }
        let _ = self.item_scopes.insert(
            ctx.loop_id.to_owned(),
            serde_json::json!({ "batch": batch_scope }),
        );
        let mut after_vec = ctx.parent_iteration_vector.to_vec();
        after_vec.push(u32::try_from(ctx.batch_idx).unwrap_or(u32::MAX));
        let after_frame = ExecutionFrame::AfterBatch {
            input_digest: canonical_jcs_digest(&inputs)?,
            summary: summary.clone(),
            is_composite_after: !matches!(after_node.kind(), NodeKind::Action(_)),
            nested_suffix: ctx.parent_nested_suffix.to_owned(),
            iteration_vector: after_vec,
        };
        let after_res = self.execute_node(after_node, &after_frame);
        let _ = self.item_scopes.remove(ctx.loop_id);
        after_res?;
        self.action_port
            .on_for_each_batch_completed(ctx.loop_activation_key, summary)
    }

    fn execute_for_each_batch(
        &mut self,
        ctx: &ForEachBatchContext<'_>,
        chunk: &[Value],
        meta_chunk: &[(Sha256Digest, usize)],
    ) -> Result<(BatchSummary, Vec<Value>), AutomationError> {
        let start_index = ctx.batch_idx * ctx.batch_size;
        let end_exclusive = start_index + chunk.len();
        let mut batch_digests = Vec::with_capacity(chunk.len());
        let mut batch_entries = Vec::with_capacity(chunk.len());
        let mut latest_item_results_ref: Option<String> = None;
        let mut inputs = Vec::new();

        for (offset, (item, (item_digest, occ))) in chunk.iter().zip(meta_chunk.iter()).enumerate()
        {
            let item_index = start_index + offset;
            self.action_port.checkpoint_poll()?;
            self.results = ctx.baseline_results.clone();
            let _ = self.item_scopes.insert(
                ctx.loop_id.to_owned(),
                serde_json::json!({
                    "index": item_index,
                    "value": item,
                    "item_digest": item_digest.as_prefixed_str(),
                    "data_revision_ref": ctx.data_revision_ref,
                }),
            );
            let mut item_vec = ctx.parent_iteration_vector.to_vec();
            item_vec.push(u32::try_from(item_index).unwrap_or(u32::MAX));
            let item_frame = ExecutionFrame::Item {
                item_index,
                item: item.clone(),
                item_digest: *item_digest,
                occurrence: *occ,
                nested_suffix: ctx.parent_nested_suffix.to_owned(),
                iteration_vector: item_vec,
            };
            let step_res = self.execute_node(ctx.fe.body(), &item_frame);
            let _ = self.item_scopes.remove(ctx.loop_id);
            step_res?;
            let item_res_digest = item_result_digest(item_index, item, &self.results)?;
            let item_outputs: serde_json::Map<String, Value> = self
                .results
                .iter()
                .filter(|(k, v)| ctx.baseline_results.get(*k) != Some(*v))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            batch_entries.push(serde_json::json!({
                "item_index": item_index,
                "item_digest": item_digest.as_prefixed_str(),
                "data_revision_ref": ctx.data_revision_ref,
                "outputs": Value::Object(item_outputs),
                "result_digest": item_res_digest.as_prefixed_str(),
            }));
            if let Some(published) = self.action_port.on_for_each_item_completed_with_results(
                ctx.loop_activation_key,
                item_index,
                ctx.batch_size,
                ctx.fe.after_batch().is_some(),
                start_index,
                &batch_entries,
            )? {
                latest_item_results_ref = Some(published);
            }
            if ctx.is_top_level {
                self.total_completed = self.total_completed.saturating_add(1);
            }
            if ctx.fe.after_batch().is_some() {
                inputs.push(canonical_jcs_digest(&(item_index, item))?);
            }
            batch_digests.push(item_res_digest);
        }

        let summary = BatchSummary {
            start_index,
            end_exclusive,
            completed_count: chunk.len(),
            is_last: ctx.batch_idx + 1 == ctx.total_batches,
            item_results_digest: canonical_jcs_digest(&batch_digests)?,
            item_results_ref: latest_item_results_ref,
        };
        if let Some(after_node) = ctx.fe.after_batch() {
            self.execute_after_batch_node(ctx, after_node, &summary, &inputs)?;
        }
        Ok((summary, batch_entries))
    }

    fn action_outputs(&self, key: &str, fallback: Value) -> Result<Value, AutomationError> {
        match self.action_port.observed_outputs(key) {
            Some(outputs) if outputs.is_object() => Ok(outputs),
            Some(_) => Err(AutomationError::ContractViolation {
                reason: "les sorties observées d'une action doivent être un objet".to_owned(),
            }),
            None => Ok(fallback),
        }
    }

    fn execute_action_node(
        &mut self,
        leaf_id: &str,
        action: &ActionNode,
        frame: &ExecutionFrame,
    ) -> Result<Value, AutomationError> {
        self.account_step()?;
        let key = frame.item_barrier_key(self.workflow_id, leaf_id);
        match self.effect_barrier.state(&key) {
            Some(ActionState::ObservedSuccess) => {
                self.action_port.validate_action_implementation(leaf_id)?;
                let fallback_outputs = match frame {
                    ExecutionFrame::AfterBatch { summary, .. } => serde_json::json!({
                        "replayed_confirmed": true,
                        "batch_start": summary.start_index,
                        "batch_end": summary.end_exclusive,
                    }),
                    ExecutionFrame::Root | ExecutionFrame::Item { .. } => serde_json::json!({
                        "replayed_confirmed": true,
                    }),
                };
                let outputs = self.action_outputs(&key, fallback_outputs)?;
                let out = serde_json::json!({"status": "succeeded", "outputs": outputs});
                let _ = self.results.insert(leaf_id.to_owned(), out.clone());
                return Ok(out);
            }
            Some(
                ActionState::Dispatching
                | ActionState::InFlight
                | ActionState::OutcomeUnknown
                | ActionState::CancelRequested,
            ) => {
                return Err(AutomationError::UnresolvedEffect {
                    effect_key: self.effect_barrier.preferred_reconcile_key(&key),
                });
            }
            Some(ActionState::Denied) => {
                return Err(AutomationError::PermissionDenied {
                    reason: format!("effet `{key}` formellement refusé"),
                });
            }
            None
            | Some(
                ActionState::Prepared
                | ActionState::Authorizing
                | ActionState::ApprovalRequired
                | ActionState::Authorized
                | ActionState::ObservedFailure
                | ActionState::Cancelled,
            ) => {}
        }

        // Les séquences sans boucle ont elles aussi une frontière entre actions.
        self.action_port.checkpoint_poll()?;
        self.action_port.validate_action_implementation(leaf_id)?;
        match frame {
            ExecutionFrame::AfterBatch {
                summary,
                is_composite_after,
                ..
            } => {
                let _ = is_composite_after;
                self.execute_after_batch_action(leaf_id, key, summary)
            }
            ExecutionFrame::Root => self.dispatch_item_action(
                leaf_id,
                0,
                &Value::Null,
                action.scope_key().as_str(),
                &key,
            ),
            ExecutionFrame::Item {
                item_index, item, ..
            } => self.dispatch_item_action(
                leaf_id,
                *item_index,
                item,
                action.scope_key().as_str(),
                &key,
            ),
        }
    }

    fn execute_after_batch_action(
        &mut self,
        leaf_id: &str,
        key: String,
        summary: &BatchSummary,
    ) -> Result<Value, AutomationError> {
        match self
            .action_port
            .execute_batch_hook_with_key(leaf_id, summary, &key)
        {
            Ok(()) => {
                // Commit the successful callback before decoding the optional result.
                // A report read error must not cause another call on resume.
                self.effect_barrier.mark_succeeded(key.clone());
                let outputs = self.action_outputs(
                    &key,
                    serde_json::json!({
                        "batch_start": summary.start_index,
                        "batch_end": summary.end_exclusive,
                    }),
                )?;
                let out = serde_json::json!({
                    "status": "succeeded",
                    "outputs": outputs,
                });
                let _ = self.results.insert(leaf_id.to_owned(), out.clone());
                Ok(out)
            }
            Err(AutomationError::UnresolvedEffect { effect_key }) => {
                self.effect_barrier
                    .mark_unknown_with_alias(key, &effect_key);
                Err(AutomationError::UnresolvedEffect { effect_key })
            }
            Err(AutomationError::BusinessPostconditionFailed {
                detail,
                locked_effect_key,
            }) => {
                if let Some(logical) = &locked_effect_key {
                    self.effect_barrier.mark_unknown_with_alias(key, logical);
                }
                Err(AutomationError::BusinessPostconditionFailed {
                    detail,
                    locked_effect_key,
                })
            }
            Err(other) => Err(other),
        }
    }

    fn dispatch_item_action(
        &mut self,
        leaf_id: &str,
        item_index: usize,
        item: &Value,
        scope_key: &str,
        key: &str,
    ) -> Result<Value, AutomationError> {
        let outcome = self
            .action_port
            .execute_item_with_key(leaf_id, item_index, item, scope_key, key)?;

        // R1 : évaluer EffectStatus::Unknown puis mutation_count > 0 AVANT validate_target_observation.
        if let EffectStatus::Unknown { effect_key } = outcome.effect {
            self.effect_barrier
                .mark_unknown_with_alias(key, &effect_key);
            return Err(AutomationError::UnresolvedEffect { effect_key });
        }
        if let Err(target_err) = validate_target_observation(&outcome.target) {
            if outcome.mutation_count > 0 {
                self.effect_barrier.mark_unknown(key);
            }
            return Err(target_err);
        }

        match outcome.effect {
            EffectStatus::Succeeded => {
                self.effect_barrier.mark_succeeded(key);
                let fallback = match &outcome.target {
                    TargetObservation::UniqueMatch {
                        target_id,
                        business_identity,
                    } => serde_json::json!({
                        "mutation_count": outcome.mutation_count,
                        "target_id": target_id,
                        "business_identity": business_identity,
                    }),
                    _ => serde_json::json!({ "mutation_count": outcome.mutation_count }),
                };
                let out = serde_json::json!({
                    "status": "succeeded",
                    "outputs": self.action_outputs(key, fallback)?,
                });
                let _ = self.results.insert(leaf_id.to_owned(), out.clone());
                Ok(out)
            }
            EffectStatus::BusinessMismatch { detail } => {
                let locked_effect_key = if outcome.mutation_count > 0 {
                    self.effect_barrier.mark_unknown(key);
                    Some(key.to_owned())
                } else {
                    None
                };
                Err(AutomationError::BusinessPostconditionFailed {
                    detail,
                    locked_effect_key,
                })
            }
            EffectStatus::Unknown { effect_key } => {
                self.effect_barrier
                    .mark_unknown_with_alias(key, &effect_key);
                Err(AutomationError::UnresolvedEffect { effect_key })
            }
        }
    }
}

fn resolve_json_pointer<'a>(root: &'a Value, suffix: &str) -> Option<&'a Value> {
    if suffix.is_empty() {
        return Some(root);
    }
    let mut cur = root;
    for raw_seg in suffix.split('/') {
        let seg = raw_seg.replace("~1", "/").replace("~0", "~");
        match cur {
            Value::Object(map) => cur = map.get(&seg)?,
            Value::Array(arr) => {
                let idx = seg.parse::<usize>().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

fn validate_target_observation(target: &TargetObservation) -> Result<(), AutomationError> {
    match target {
        TargetObservation::UniqueMatch { .. } => Ok(()),
        TargetObservation::Missing => Err(AutomationError::TargetMissing {
            target: "selector".to_owned(),
        }),
        TargetObservation::Ambiguous { candidate_count } => Err(AutomationError::TargetAmbiguous {
            target: "selector".to_owned(),
            candidate_count: *candidate_count,
        }),
        TargetObservation::IdentityDrift { expected, observed } => {
            Err(AutomationError::TargetDrift {
                expected: expected.clone(),
                observed: observed.clone(),
            })
        }
    }
}

fn check_items_byte_budget(items: &[Value], max_bytes: usize) -> Result<(), AutomationError> {
    struct ByteBudget {
        remaining: usize,
        written: usize,
    }
    impl Write for ByteBudget {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written = self.written.saturating_add(buf.len());
            self.remaining = self
                .remaining
                .checked_sub(buf.len())
                .ok_or(io::ErrorKind::InvalidData)?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut counter = ByteBudget {
        remaining: max_bytes,
        written: 0,
    };
    serde_json::to_writer(&mut counter, items).map_err(|_| AutomationError::BoundExceeded {
        resource: "for_each_bytes",
        actual: u64::try_from(counter.written).unwrap_or(u64::MAX),
        limit: u64::try_from(max_bytes).unwrap_or(u64::MAX),
    })
}

// ---------------------------------------------------------------------------
// Rapprochement réel `template.reconcile-csv` sans modèle
// ---------------------------------------------------------------------------

/// Côté du rapprochement CSV (`left` = référence, `right` = comparé).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconcileSide {
    /// Export CSV gauche (référence).
    Left,
    /// Export CSV droit (comparé).
    Right,
}

/// Configuration fermée du moteur `template.reconcile-csv`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconcileCsvConfig {
    /// Profil de parsing de l'export gauche.
    pub left_profile: CsvParseProfile,
    /// Profil de parsing de l'export droit.
    pub right_profile: CsvParseProfile,
    /// Colonne clé primaire de jointure (chaîne conservant les zéros initiaux).
    pub join_key: String,
    /// Colonnes textuelles à comparer (si vide et `amount_columns` vide, compare les colonnes communes).
    pub compare_columns: Vec<String>,
    /// Colonnes de montants entiers mineurs à comparer et totaliser.
    pub amount_columns: Vec<String>,
    /// Politique sur doublons de `join_key`.
    pub duplicate_policy: DuplicateKeyPolicy,
    /// Nombre maximal de lignes par fichier.
    pub max_items: usize,
    /// Taille maximale en octets par fichier.
    pub max_bytes: usize,
    /// Nombre maximal d'étapes mécaniques (lignes analysées gauche + droite).
    pub max_steps: u64,
}

/// Écart détecté entre les deux sources CSV rapprochées.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReconciliationDiscrepancy {
    /// Clé primaire dupliquée sur l'un des deux fichiers.
    DuplicateKey {
        /// Fichier contenant le doublon.
        side: ReconcileSide,
        /// Clé primaire en doublon.
        key: String,
        /// Indices des lignes portant cette clé.
        row_indices: Vec<usize>,
    },
    /// Ligne présente à gauche absente à droite.
    MissingInRight {
        /// Clé primaire.
        key: String,
        /// Index dans l'export gauche.
        left_row_index: usize,
        /// Empreinte de la ligne gauche.
        left_row_digest: Sha256Digest,
    },
    /// Ligne présente à droite absente à gauche.
    MissingInLeft {
        /// Clé primaire.
        key: String,
        /// Index dans l'export droit.
        right_row_index: usize,
        /// Empreinte de la ligne droite.
        right_row_digest: Sha256Digest,
    },
    /// Divergence de valeur ou de montant sur une colonne pour une même clé.
    ColumnMismatch {
        /// Clé primaire.
        key: String,
        /// Nom de la colonne divergente.
        column: String,
        /// Valeur brute à gauche.
        left_value: String,
        /// Valeur brute à droite.
        right_value: String,
        /// Écart arithmétique (`left - right`) pour les colonnes de montants entiers.
        #[serde(with = "super::option_decimal_i128")]
        amount_delta_minor: Option<i128>,
    },
}

/// Totaux entiers exacts calculés pour une colonne de montant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AmountColumnTotals {
    /// Nom de la colonne de montant.
    pub column: String,
    /// Somme côté gauche en unités mineures.
    #[serde(with = "super::decimal_i128")]
    pub left_total_minor: i128,
    /// Somme côté droit en unités mineures.
    #[serde(with = "super::decimal_i128")]
    pub right_total_minor: i128,
    /// Différence `left_total_minor - right_total_minor`.
    #[serde(with = "super::decimal_i128")]
    pub delta_minor: i128,
}

/// Agrégats de synthèse du rapprochement CSV.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconciliationSummary {
    /// Nombre de lignes importées à gauche.
    pub left_row_count: usize,
    /// Nombre de lignes importées à droite.
    pub right_row_count: usize,
    /// Nombre de clés concordant intégralement.
    pub matched_count: usize,
    /// Nombre de clés manquantes à gauche.
    pub missing_left_count: usize,
    /// Nombre de clés manquantes à droite.
    pub missing_right_count: usize,
    /// Nombre d'écarts de colonnes ou montants détectés.
    pub mismatch_count: usize,
    /// Nombre de groupes de clés en doublon.
    pub duplicate_count: usize,
    /// Totaux par colonne de montant.
    pub amount_totals: Vec<AmountColumnTotals>,
}

/// Rapport structuré déterministe produit par `template.reconcile-csv` (`REQ-AUTO-015`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconciliationReport {
    /// Version de schéma du rapport.
    pub schema_version: String,
    /// Empreinte SHA-256 de la révision CSV gauche.
    pub left_source_digest: Sha256Digest,
    /// Empreinte SHA-256 de la révision CSV droite.
    pub right_source_digest: Sha256Digest,
    /// Clé de jointure utilisée.
    pub join_key: String,
    /// Colonnes textuelles comparées.
    pub compare_columns: Vec<String>,
    /// Colonnes de montants comparées.
    pub amount_columns: Vec<String>,
    /// Politique de doublons appliquée.
    pub duplicate_policy: DuplicateKeyPolicy,
    /// Compteurs et totaux déterministes.
    pub summary: ReconciliationSummary,
    /// Liste ordonnée des écarts observés.
    pub discrepancies: Vec<ReconciliationDiscrepancy>,
    /// `true` si aucun écart ni doublon n'a été détecté.
    pub all_matched: bool,
    /// Compteur d'appels modèle (`0` garanti).
    pub model_dispatch_count: u64,
    /// Tentatives d'appel modèle bloquées.
    pub model_denied_attempt_count: u64,
    /// Empreinte SHA-256 RFC 8785 du rapport complet.
    pub report_digest: Sha256Digest,
}

#[derive(Serialize)]
struct ReconciliationDigestBody<'a> {
    schema_version: &'a str,
    left_source_digest: Sha256Digest,
    right_source_digest: Sha256Digest,
    join_key: &'a str,
    compare_columns: &'a [String],
    amount_columns: &'a [String],
    duplicate_policy: DuplicateKeyPolicy,
    summary: &'a ReconciliationSummary,
    discrepancies: &'a [ReconciliationDiscrepancy],
    all_matched: bool,
}

impl ReconciliationReport {
    /// Recalcule et vérifie l'empreinte RFC 8785 du rapport déterministe.
    #[must_use]
    pub fn verify_digest(&self) -> bool {
        let body = ReconciliationDigestBody {
            schema_version: &self.schema_version,
            left_source_digest: self.left_source_digest,
            right_source_digest: self.right_source_digest,
            join_key: &self.join_key,
            compare_columns: &self.compare_columns,
            amount_columns: &self.amount_columns,
            duplicate_policy: self.duplicate_policy,
            summary: &self.summary,
            discrepancies: &self.discrepancies,
            all_matched: self.all_matched,
        };
        canonical_jcs_digest(&body).is_ok_and(|digest| digest == self.report_digest)
    }
}

/// Exécute le rapprochement déterministe sans modèle de deux exports CSV (`template.reconcile-csv`).
///
/// Valide intégralement les deux révisions CSV avant toute comparaison. Sous
/// `DuplicateKeyPolicy::Block`, tout doublon de `join_key` échoue avant de conclure.
///
/// # Errors
/// Retourne [`AutomationError`] si le gate autorise des modèles, si l'un des CSV est malformé
/// ou dépasse les bornes, si une colonne requise manque ou si des doublons sont bloqués.
#[expect(
    clippy::too_many_lines,
    reason = "Rapprochement complet en phases linéaires : import, indexation, écarts, totaux et empreinte"
)]
pub fn execute_reconcile_csv<P: ModelCallPort>(
    left_bytes: &[u8],
    right_bytes: &[u8],
    config: &ReconcileCsvConfig,
    gate: &mut ModelDispatchGate<'_, P>,
) -> Result<ReconciliationReport, AutomationError> {
    if gate.policy() != ModelPolicy::Forbidden || gate.mode() != ExecutionMode::DeterministicReplay
    {
        return Err(AutomationError::ModePolicyMismatch {
            reason: "template.reconcile-csv exige model_policy=forbidden".to_owned(),
        });
    }
    if config.join_key.trim().is_empty() {
        return Err(AutomationError::InputInvalid {
            message: "join_key ne peut pas être vide".to_owned(),
        });
    }

    let left_profile = bounded_csv_profile(&config.left_profile, config)?;
    let right_profile = bounded_csv_profile(&config.right_profile, config)?;
    let schema = build_reconcile_schema(config);

    let left_rev = import_csv_revision(left_bytes, &left_profile, Some(&schema), 1, None)?;
    let right_rev = import_csv_revision(right_bytes, &right_profile, Some(&schema), 1, None)?;

    let total_steps = u64::try_from(left_rev.rows.len() + right_rev.rows.len()).unwrap_or(u64::MAX);
    if total_steps > config.max_steps {
        return Err(AutomationError::BoundExceeded {
            resource: "reconcile_steps",
            actual: total_steps,
            limit: config.max_steps,
        });
    }

    let compare_columns = resolve_compare_columns(config, &left_rev, &right_rev)?;
    let amount_columns = unique_columns(&config.amount_columns);
    let (left_map, left_dups) = index_rows_by_key(&left_rev, &config.join_key);
    let (right_map, right_dups) = index_rows_by_key(&right_rev, &config.join_key);

    if config.duplicate_policy == DuplicateKeyPolicy::Block
        && (!left_dups.is_empty() || !right_dups.is_empty())
    {
        let first_dup = left_dups
            .keys()
            .next()
            .or_else(|| right_dups.keys().next())
            .map_or("", String::as_str);
        return Err(AutomationError::InputInvalid {
            message: format!(
                "clé primaire `{first_dup}` dupliquée dans les exports CSV (politique=block)"
            ),
        });
    }

    let mut discrepancies = Vec::new();
    let mut duplicate_count = 0_usize;
    for (side, dups) in [
        (ReconcileSide::Left, &left_dups),
        (ReconcileSide::Right, &right_dups),
    ] {
        for (key, row_indices) in dups {
            duplicate_count += 1;
            discrepancies.push(ReconciliationDiscrepancy::DuplicateKey {
                side,
                key: key.clone(),
                row_indices: row_indices.clone(),
            });
        }
    }

    let mut all_keys: BTreeSet<&str> = BTreeSet::new();
    all_keys.extend(left_map.keys().map(String::as_str));
    all_keys.extend(right_map.keys().map(String::as_str));

    let mut matched_count = 0_usize;
    let mut missing_left_count = 0_usize;
    let mut missing_right_count = 0_usize;
    let mut mismatch_count = 0_usize;

    for key in all_keys {
        match (left_map.get(key), right_map.get(key)) {
            (Some(_), Some(_)) if left_dups.contains_key(key) || right_dups.contains_key(key) => {
                // Both exports contain this key, but there is no unique pairing.
            }
            (Some(left_row), Some(right_row)) => {
                let row_mismatches = compare_matched_rows(
                    key,
                    left_row,
                    right_row,
                    &compare_columns,
                    &amount_columns,
                )?;
                if row_mismatches.is_empty() {
                    matched_count += 1;
                } else {
                    mismatch_count += row_mismatches.len();
                    discrepancies.extend(row_mismatches);
                }
            }
            (Some(left_row), None) => {
                missing_right_count += 1;
                discrepancies.push(ReconciliationDiscrepancy::MissingInRight {
                    key: key.to_owned(),
                    left_row_index: left_row.row_index,
                    left_row_digest: left_row.row_digest,
                });
            }
            (None, Some(right_row)) => {
                missing_left_count += 1;
                discrepancies.push(ReconciliationDiscrepancy::MissingInLeft {
                    key: key.to_owned(),
                    right_row_index: right_row.row_index,
                    right_row_digest: right_row.row_digest,
                });
            }
            (None, None) => {}
        }
    }

    let amount_totals = compute_amount_totals(&amount_columns, &left_rev, &right_rev)?;
    let summary = ReconciliationSummary {
        left_row_count: left_rev.rows.len(),
        right_row_count: right_rev.rows.len(),
        matched_count,
        missing_left_count,
        missing_right_count,
        mismatch_count,
        duplicate_count,
        amount_totals,
    };
    let all_matched = discrepancies.is_empty();
    let schema_version = "unleash.reconcile-csv-report.v1".to_owned();
    let report_digest = canonical_jcs_digest(&ReconciliationDigestBody {
        schema_version: &schema_version,
        left_source_digest: left_rev.normalized_digest,
        right_source_digest: right_rev.normalized_digest,
        join_key: &config.join_key,
        compare_columns: &compare_columns,
        amount_columns: &amount_columns,
        duplicate_policy: config.duplicate_policy,
        summary: &summary,
        discrepancies: &discrepancies,
        all_matched,
    })?;

    Ok(ReconciliationReport {
        schema_version,
        left_source_digest: left_rev.normalized_digest,
        right_source_digest: right_rev.normalized_digest,
        join_key: config.join_key.clone(),
        compare_columns,
        amount_columns,
        duplicate_policy: config.duplicate_policy,
        summary,
        discrepancies,
        all_matched,
        model_dispatch_count: gate.dispatch_count(),
        model_denied_attempt_count: gate.denied_attempt_count(),
        report_digest,
    })
}

fn bounded_csv_profile(
    base: &CsvParseProfile,
    config: &ReconcileCsvConfig,
) -> Result<CsvParseProfile, AutomationError> {
    if config.max_items == 0 || config.max_bytes == 0 {
        return Err(AutomationError::BoundExceeded {
            resource: "reconcile_bounds",
            actual: 0,
            limit: 1,
        });
    }
    let mut profile = base.clone();
    profile.max_rows = profile.max_rows.min(config.max_items);
    profile.max_bytes = profile.max_bytes.min(config.max_bytes);
    Ok(profile)
}

fn build_reconcile_schema(config: &ReconcileCsvConfig) -> CsvSchema {
    let mut columns = vec![CsvColumnSchema {
        name: config.join_key.clone(),
        column_type: ColumnType::IdentifierString,
        required: true,
        unique: false,
    }];
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let _ = seen.insert(&config.join_key);

    for col in &config.amount_columns {
        if seen.insert(col.as_str()) {
            columns.push(CsvColumnSchema {
                name: col.clone(),
                column_type: ColumnType::IntegerMinorUnits,
                required: true,
                unique: false,
            });
        }
    }
    for col in &config.compare_columns {
        if seen.insert(col.as_str()) {
            columns.push(CsvColumnSchema {
                name: col.clone(),
                column_type: ColumnType::Text,
                required: false,
                unique: false,
            });
        }
    }
    CsvSchema {
        columns,
        row_id_column: None,
    }
}

// A user can select the same column repeatedly. Keep its first position for
// comparisons, totals and the report, as the import schema already does.
fn unique_columns(columns: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    columns
        .iter()
        .filter(|name| seen.insert(name.as_str()))
        .cloned()
        .collect()
}

fn resolve_compare_columns(
    config: &ReconcileCsvConfig,
    left: &AutomationDataRevision,
    right: &AutomationDataRevision,
) -> Result<Vec<String>, AutomationError> {
    for column in &config.compare_columns {
        if !left.headers.contains(column) || !right.headers.contains(column) {
            return Err(AutomationError::InputInvalid {
                message: format!("colonne de comparaison `{column}` absente d'un export CSV"),
            });
        }
    }
    if !config.compare_columns.is_empty() || !config.amount_columns.is_empty() {
        return Ok(unique_columns(&config.compare_columns));
    }
    let right_set: BTreeSet<&str> = right.headers.iter().map(String::as_str).collect();
    let common: Vec<String> = left
        .headers
        .iter()
        .filter(|h| h.as_str() != config.join_key && right_set.contains(h.as_str()))
        .cloned()
        .collect();
    if common.is_empty() && left.headers != right.headers {
        return Err(AutomationError::InputInvalid {
            message: "aucune colonne commune comparable entre les deux fichiers CSV".to_owned(),
        });
    }
    Ok(common)
}

fn index_rows_by_key<'a>(
    rev: &'a AutomationDataRevision,
    join_key: &str,
) -> (
    BTreeMap<String, &'a CsvDataRow>,
    BTreeMap<String, Vec<usize>>,
) {
    let mut positions: BTreeMap<String, Vec<&'a CsvDataRow>> = BTreeMap::new();
    for row in &rev.rows {
        let key = row.raw_cells.get(join_key).cloned().unwrap_or_default();
        positions.entry(key).or_default().push(row);
    }
    let mut representatives = BTreeMap::new();
    let mut duplicates = BTreeMap::new();
    for (key, group) in positions {
        if group.len() > 1 {
            let indices = group.iter().map(|r| r.row_index).collect();
            let _ = duplicates.insert(key.clone(), indices);
        }
        // Keep the first occurrence as provenance for a missing-key detail.
        if let Some(row) = group.into_iter().next() {
            let _ = representatives.insert(key, row);
        }
    }
    (representatives, duplicates)
}

fn compare_matched_rows(
    key: &str,
    left_row: &CsvDataRow,
    right_row: &CsvDataRow,
    compare_columns: &[String],
    amount_columns: &[String],
) -> Result<Vec<ReconciliationDiscrepancy>, AutomationError> {
    let mut diffs = Vec::new();
    for col in compare_columns {
        let lval = left_row.raw_cells.get(col).map_or("", String::as_str);
        let rval = right_row.raw_cells.get(col).map_or("", String::as_str);
        if lval != rval {
            diffs.push(ReconciliationDiscrepancy::ColumnMismatch {
                key: key.to_owned(),
                column: col.clone(),
                left_value: lval.to_owned(),
                right_value: rval.to_owned(),
                amount_delta_minor: None,
            });
        }
    }
    for col in amount_columns {
        let l_raw = left_row.raw_cells.get(col).map_or("", String::as_str);
        let r_raw = right_row.raw_cells.get(col).map_or("", String::as_str);
        let l_int = parse_minor_i128(l_raw, col)?;
        let r_int = parse_minor_i128(r_raw, col)?;
        if l_int != r_int {
            let Some(delta) = l_int.checked_sub(r_int) else {
                return Err(bound_max("amount_delta_minor"));
            };
            diffs.push(ReconciliationDiscrepancy::ColumnMismatch {
                key: key.to_owned(),
                column: col.clone(),
                left_value: l_raw.to_owned(),
                right_value: r_raw.to_owned(),
                amount_delta_minor: Some(delta),
            });
        }
    }
    Ok(diffs)
}

const fn bound_max(resource: &'static str) -> AutomationError {
    AutomationError::BoundExceeded {
        resource,
        actual: u64::MAX,
        limit: u64::MAX,
    }
}

fn compute_amount_totals(
    amount_columns: &[String],
    left_rev: &AutomationDataRevision,
    right_rev: &AutomationDataRevision,
) -> Result<Vec<AmountColumnTotals>, AutomationError> {
    let mut out = Vec::with_capacity(amount_columns.len());
    for col in amount_columns {
        let left_total = sum_column_minor(left_rev, col)?;
        let right_total = sum_column_minor(right_rev, col)?;
        let Some(delta) = left_total.checked_sub(right_total) else {
            return Err(bound_max("amount_total_delta"));
        };
        out.push(AmountColumnTotals {
            column: col.clone(),
            left_total_minor: left_total,
            right_total_minor: right_total,
            delta_minor: delta,
        });
    }
    Ok(out)
}

fn sum_column_minor(rev: &AutomationDataRevision, col: &str) -> Result<i128, AutomationError> {
    let mut sum = 0_i128;
    for row in &rev.rows {
        let raw = row.raw_cells.get(col).map_or("", String::as_str);
        let val = parse_minor_i128(raw, col)?;
        let Some(next) = sum.checked_add(val) else {
            return Err(bound_max("amount_total_sum"));
        };
        sum = next;
    }
    Ok(sum)
}

fn parse_minor_i128(raw: &str, col: &str) -> Result<i128, AutomationError> {
    raw.trim()
        .parse::<i128>()
        .map_err(|_| AutomationError::InputInvalid {
            message: format!("montant entier invalide `{raw}` dans la colonne `{col}`"),
        })
}

fn item_result_digest(
    index: usize,
    item: &Value,
    results: &BTreeMap<String, Value>,
) -> Result<Sha256Digest, AutomationError> {
    canonical_jcs_digest(&(index, item, results))
}

#[test]
fn t_f019_m16_item_digest_binds_observed_output() {
    let digest = |value| {
        item_result_digest(
            0,
            &serde_json::json!({"row_id":"a"}),
            &BTreeMap::from([(
                "probe".to_owned(),
                serde_json::json!({"status":"succeeded","outputs":{"value":value}}),
            )]),
        )
        .unwrap()
    };
    assert_ne!(digest(1), digest(2));
    assert_eq!(digest(1), digest(1));
    let input_digest = Sha256Digest::from_bytes(b"same input");
    let key = |result| {
        ExecutionFrame::AfterBatch {
            input_digest,
            summary: BatchSummary {
                start_index: 0,
                end_exclusive: 1,
                completed_count: 1,
                is_last: true,
                item_results_digest: digest(result),
                item_results_ref: None,
            },
            is_composite_after: false,
            nested_suffix: String::new(),
            iteration_vector: vec![0],
        }
        .with_repeat_iter(2)
        .item_barrier_key("wf", "hook")
    };
    assert_eq!(key(1), format!("wf:hook:batch:{input_digest}@r2"));
    assert_eq!(key(1), key(2));
}
