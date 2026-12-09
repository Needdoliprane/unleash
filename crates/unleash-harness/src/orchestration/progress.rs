// SPDX-License-Identifier: Apache-2.0
//! Tranche TR-D — `progress::Policy` : borne des décisions sans progression, coalescence et réarmement (`REQ-ORCH-006`, `ADR-12`, `T-F004-006`).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use unleash_domain::{AgentLevel, InvocationId, Revision};

/// Identifiant de version par défaut de la politique `DecisionProgressPolicy`.
pub const DEFAULT_POLICY_VERSION: &str = "unleash.decision_progress.v1";

/// Seuil minimal configurable de tours sans progression.
pub const MIN_NO_PROGRESS_TURNS: u32 = 1;

/// Seuil maximal configurable de tours sans progression (`ADR-12`).
pub const MAX_NO_PROGRESS_TURNS: u32 = 100;

/// Seuil par défaut de tours consécutifs sans progression admissible (`ADR-12`).
pub const DEFAULT_MAX_NO_PROGRESS_TURNS: u32 = 8;

/// État du cycle de vie d'une chaîne persistée dans `decision_chains`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChainLifecycleState {
    /// Chaîne ouverte pouvant encore admettre un tour dans son seuil.
    Open,
    /// Seuil atteint : aucune nouvelle admission sans réarmement humain explicite.
    Stalled,
    /// Chaîne définitivement close : aucun événement passé ne la rouvre.
    Closed,
}

impl ChainLifecycleState {
    /// Représentation SQL canonique (`open`, `stalled`, `closed`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Stalled => "stalled",
            Self::Closed => "closed",
        }
    }

    /// Analyse la chaîne SQL canonique issue de `decision_chains.state`.
    ///
    /// # Errors
    /// Retourne [`ProgressError::InvalidState`] pour toute valeur hors `{open, stalled, closed}`.
    pub fn parse(raw: &str) -> Result<Self, ProgressError> {
        match raw {
            "open" => Ok(Self::Open),
            "stalled" => Ok(Self::Stalled),
            "closed" => Ok(Self::Closed),
            other => Err(ProgressError::InvalidState {
                state: other.to_owned(),
            }),
        }
    }
}

/// Nature d'un candidat de progression soumis à [`Policy::finish_turn`] ou [`Policy::apply_admissible_progress`].
///
/// Selon `ADR-12` (`agent-hierarchy.md`), un message, une paraphrase, un rapport seul,
/// une création d'agent ou un log ordinaire ne constituent jamais une progression admissible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressKind {
    /// Transition d'étape contractualisée appuyée par une preuve nouvellement validée.
    StepTransitionWithEvidence,
    /// Résultat observable requis auparavant absent.
    RequiredObservableResult,
    /// Résolution attestée d'un effet externe ou d'une incertitude `outcome_unknown`.
    ExternalEffectResolved,
    /// Révision du mandat par l'autorité humaine (`ReviseMission`, `ReviseGoal`).
    HumanMandateRevision,
    /// Message humain ou paraphrase sans preuve nouvelle (non admissible).
    MessageOrParaphrase,
    /// Publication de rapport seul sans nouvelle preuve (non admissible).
    ReportOnly,
    /// Simple création d'agent sans avancée factuelle (non admissible).
    AgentCreatedOnly,
    /// Log ordinaire (non admissible).
    LogOnly,
}

impl ProgressKind {
    /// Vrai uniquement pour les classes structurellement admissibles par `ADR-12`.
    #[must_use]
    pub const fn is_admissible(self) -> bool {
        matches!(
            self,
            Self::StepTransitionWithEvidence
                | Self::RequiredObservableResult
                | Self::ExternalEffectResolved
                | Self::HumanMandateRevision
        )
    }
}

/// Référence à une preuve ou décision candidate de progression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmissibleProgress {
    /// Identifiant unique de l'événement de progrès (dédupliqué contre `last_progress_event_id`).
    pub event_id: String,
    /// Catégorie structurelle évaluée contre `ADR-12`.
    pub kind: ProgressKind,
}

/// État complet d'une chaîne de décision tel que persisté par le Store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainState {
    /// Identifiant durable de chaîne (`decision_chains.decision_chain_id`).
    pub decision_chain_id: String,
    /// Version de politique appliquée.
    pub policy_version: String,
    /// Tours consécutifs sans progression admissible.
    pub consecutive_turns: u32,
    /// Tours totaux consommés sur la chaîne (jamais réinitialisés).
    pub cumulative_turns: u32,
    /// Réservations en vol non encore classées.
    pub reserved_turns: u32,
    /// Coût cumulé en micro-unités (jamais réinitialisé).
    pub cumulative_cost_micros: u64,
    /// Dernier événement de progrès déjà appliqué (déduplication).
    pub last_progress_event_id: Option<String>,
    /// État courant de la chaîne (`open`, `stalled`, `closed`).
    pub state: ChainLifecycleState,
    /// Révision courante de la ligne.
    pub revision: Revision,
    /// Ensemble des invocations déjà réservées (garantit l'idempotence en cas de redelivery).
    pub reserved_invocation_ids: BTreeSet<InvocationId>,
}

/// Demande de réservation d'un tour sur la chaîne avant admission d'une invocation de contrôle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnReservationRequest {
    /// Invocation candidate à l'admission.
    pub invocation_id: InvocationId,
    /// Niveau hiérarchique du leader (`N+1` ou `N+2`) — l'alternance ne réinitialise jamais le compteur.
    pub leader_level: AgentLevel,
}

/// Notification déterministe produite lorsque la borne `max_no_progress_turns` est atteinte.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionStalledNotice {
    /// Chaîne bloquée.
    pub decision_chain_id: String,
    /// Code de raison canonique de l'alerte/événement.
    pub reason_code: String,
    /// Tours consécutifs atteints sans progrès.
    pub consecutive_turns: u32,
    /// Tours cumulés historiques.
    pub cumulative_turns: u32,
    /// Coût cumulé conservé.
    pub cumulative_cost_micros: u64,
    /// Plafond appliqué.
    pub max_no_progress_turns: u32,
    /// Vrai si cette évaluation bascule la chaîne de `open` à `stalled`.
    pub newly_stalled: bool,
}

/// Issue de [`Policy::try_reserve_turn`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnReservationOutcome {
    /// Réservation déjà enregistrée pour cette `invocation_id` (crash/redelivery sans double débit).
    AlreadyReserved,
    /// Tour réservé : `state` contient `reserved_turns` et `revision` mis à jour.
    Reserved,
    /// Seuil atteint ou chaîne déjà bloquée : admission refusée, `DecisionStalled` à journaliser.
    Stalled(DecisionStalledNotice),
}

/// Issue déclarée d'un tour de décision terminé.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnCompletion {
    /// Invocation achevée.
    pub invocation_id: InvocationId,
    /// Vrai si cette invocation tenait une réservation de chaîne.
    pub release_reservation: bool,
    /// Coût monétaire ou budgétaire du tour (en micro-unités, toujours cumulé).
    pub cost_micros: u64,
    /// Événement éventuel de progression observé au cours du tour.
    pub progress: Option<AdmissibleProgress>,
}

/// Résultat durable calculé par [`Policy::finish_turn`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnCompletionOutcome {
    /// Vrai si une progression admissible nouvelle a réarmé `consecutive_turns` à `0`.
    pub progressed: bool,
    /// Vrai si une progression admissible a fait repasser la chaîne de `stalled` à `open`.
    pub rearmed: bool,
    /// Vrai si `consecutive_turns + reserved_turns >= max_no_progress_turns` à l'issue du tour
    /// (le prochain tour sans progrès basculera la chaîne en `stalled`).
    pub threshold_reached: bool,
    /// Notification émise uniquement si la chaîne se trouvait déjà en état `stalled`.
    pub stalled_notice: Option<DecisionStalledNotice>,
}

/// Issue de [`Policy::apply_admissible_progress`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressApplicationOutcome {
    /// Événement déjà dédupliqué via `last_progress_event_id`.
    AlreadyApplied,
    /// Événement non admissible selon `ADR-12` (compteur consécutif conservé).
    IgnoredNonAdmissible,
    /// Compteur consécutif remis à zéro ; `rearmed == true` si la chaîne sort de `stalled`.
    Applied {
        /// Indique si la chaîne est repassée de `stalled` à `open`.
        rearmed: bool,
    },
}

/// Classification d'un événement candidat au réveil d'un leader dans la mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeupEventKind {
    /// Message humain adressé ou visible.
    HumanMessage,
    /// Blocage ou incident nécessitant décision.
    BlockingIncident,
    /// Demande ou réception de correction.
    CorrectionAvailable,
    /// Conflit de priorité ou de dépendance intermissions.
    PriorityConflict,
    /// Révision ou changement affectant une décision ouverte.
    MandateRevision,
    /// Log ordinaire ou heartbeat pouvant être coalescé sans appel LLM immédiat.
    OrdinaryLog,
}

impl WakeupEventKind {
    /// Vrai si l'événement doit conserver son réveil sans jamais être supprimé par la coalescence.
    #[must_use]
    pub const fn is_urgent(self) -> bool {
        !matches!(self, Self::OrdinaryLog)
    }
}

/// Référence minimale à un événement/message candidat à la mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeupEventRef {
    /// Identifiant de l'événement ou message.
    pub event_id: String,
    /// Catégorie de réveil.
    pub kind: WakeupEventKind,
    /// Clé optionnelle de regroupement.
    pub coalescing_key: Option<String>,
}

/// Résultat déterministe de coalescence de mailbox sans remise à zéro du compteur de chaîne.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CoalescedWakeupBatch {
    /// Événements urgents conservés individuellement dans l'ordre d'arrivée.
    pub urgent_event_ids: Vec<String>,
    /// Logs ordinaires regroupés en un seul lot.
    pub coalesced_log_event_ids: Vec<String>,
    /// Vrai si un réveil immédiat est requis par au moins un événement urgent.
    pub requires_immediate_wake: bool,
}

/// Politique pure `DecisionProgressPolicy` (`ADR-12`, `REQ-ORCH-006`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    policy_version: String,
    max_no_progress_turns: u32,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            policy_version: DEFAULT_POLICY_VERSION.to_owned(),
            max_no_progress_turns: DEFAULT_MAX_NO_PROGRESS_TURNS,
        }
    }
}

/// Erreurs pures de configuration et transition sur une chaîne de décision.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProgressError {
    /// Seuil demandé hors plage `[1..=100]`.
    #[error(
        "max_no_progress_turns {value} hors de la plage autorisée [{MIN_NO_PROGRESS_TURNS}..={MAX_NO_PROGRESS_TURNS}]"
    )]
    InvalidThreshold {
        /// Valeur invalide reçue.
        value: u32,
    },
    /// Chaîne déjà close : toute réouverture ou nouvelle réserve est interdite.
    #[error("chaîne de décision {decision_chain_id} définitivement close")]
    ChainClosed {
        /// Identifiant de chaîne close.
        decision_chain_id: String,
    },
    /// État textuel SQL hors `{open, stalled, closed}`.
    #[error("état de chaîne inconnu : '{state}'")]
    InvalidState {
        /// État inconnu.
        state: String,
    },
}

impl Policy {
    /// Construit une politique avec le seuil configurable (`1..=100`).
    ///
    /// # Errors
    /// Retourne [`ProgressError::InvalidThreshold`] si `max_no_progress_turns` sort de `1..=100`.
    pub fn new(max_no_progress_turns: u32) -> Result<Self, ProgressError> {
        if !(MIN_NO_PROGRESS_TURNS..=MAX_NO_PROGRESS_TURNS).contains(&max_no_progress_turns) {
            return Err(ProgressError::InvalidThreshold {
                value: max_no_progress_turns,
            });
        }
        Ok(Self {
            policy_version: DEFAULT_POLICY_VERSION.to_owned(),
            max_no_progress_turns,
        })
    }

    /// Version de la politique appliquée.
    #[must_use]
    pub fn policy_version(&self) -> &str {
        &self.policy_version
    }

    /// Plafond configuré de tours consécutifs sans progression admissible.
    #[must_use]
    pub const fn max_no_progress_turns(&self) -> u32 {
        self.max_no_progress_turns
    }

    /// Évalue si `state` a atteint la borne `max_no_progress_turns` ou est déjà `stalled`.
    ///
    /// Bascule `Open -> Stalled` (et incrémente `revision`) dès `consecutive_turns + reserved_turns >= max_no_progress_turns`.
    ///
    /// # Errors
    /// Retourne [`ProgressError::ChainClosed`] si la chaîne est déjà `closed`.
    pub fn check_stall(
        &self,
        state: &mut ChainState,
    ) -> Result<Option<DecisionStalledNotice>, ProgressError> {
        if state.state == ChainLifecycleState::Closed {
            return Err(ProgressError::ChainClosed {
                decision_chain_id: state.decision_chain_id.clone(),
            });
        }
        let in_flight_or_counted = state.consecutive_turns.saturating_add(state.reserved_turns);
        if state.state == ChainLifecycleState::Stalled
            || in_flight_or_counted >= self.max_no_progress_turns
        {
            let newly_stalled = state.state != ChainLifecycleState::Stalled;
            if newly_stalled {
                state.state = ChainLifecycleState::Stalled;
                state.revision = state.revision.next();
            }
            return Ok(Some(DecisionStalledNotice {
                decision_chain_id: state.decision_chain_id.clone(),
                reason_code: "NO_PROGRESS_LIMIT".to_owned(),
                consecutive_turns: state.consecutive_turns,
                cumulative_turns: state.cumulative_turns,
                cumulative_cost_micros: state.cumulative_cost_micros,
                max_no_progress_turns: self.max_no_progress_turns,
                newly_stalled,
            }));
        }
        Ok(None)
    }

    /// Vérifie et réserve atomiquement un tour sur `state` avant admission.
    ///
    /// - Idempotent sur `req.invocation_id` (redelivery / reprise après crash sans double débit).
    /// - Indifférent à l'alternance `N+1` / `N+2` : le compteur n'est jamais réinitialisé.
    /// - Refuse dès `consecutive_turns + reserved_turns >= max_no_progress_turns` en produisant [`TurnReservationOutcome::Stalled`].
    ///
    /// # Errors
    /// Retourne [`ProgressError::ChainClosed`] si la chaîne est déjà `closed`.
    pub fn try_reserve_turn(
        &self,
        state: &mut ChainState,
        req: &TurnReservationRequest,
    ) -> Result<TurnReservationOutcome, ProgressError> {
        if state.state == ChainLifecycleState::Closed {
            return Err(ProgressError::ChainClosed {
                decision_chain_id: state.decision_chain_id.clone(),
            });
        }
        let _ = req.leader_level;
        if state.reserved_invocation_ids.contains(&req.invocation_id) {
            return Ok(TurnReservationOutcome::AlreadyReserved);
        }
        if let Some(notice) = self.check_stall(state)? {
            return Ok(TurnReservationOutcome::Stalled(notice));
        }

        state.reserved_invocation_ids.insert(req.invocation_id);
        state.reserved_turns = state.reserved_turns.saturating_add(1);
        state.revision = state.revision.next();
        Ok(TurnReservationOutcome::Reserved)
    }

    /// Clôt un tour sur la chaîne, libère sa réservation éventuelle et met à jour les compteurs.
    ///
    /// - `cumulative_turns` et `cumulative_cost_micros` sont toujours incrémentés sans jamais être remis à zéro.
    /// - Toute preuve admissible nouvelle remet `consecutive_turns` à `0`, met à jour
    ///   `last_progress_event_id` et réarme une chaîne `stalled` vers `open` (`rearmed = true`).
    /// - En l'absence de preuve admissible nouvelle, `consecutive_turns` augmente et signale
    ///   `threshold_reached = true` dès que la borne est atteinte (le basculement `Open -> Stalled`
    ///   survient à la tentative du tour suivant via [`Policy::try_reserve_turn`]).
    ///
    /// # Errors
    /// Retourne [`ProgressError::ChainClosed`] si la chaîne est `closed`.
    pub fn finish_turn(
        &self,
        state: &mut ChainState,
        completion: &TurnCompletion,
    ) -> Result<TurnCompletionOutcome, ProgressError> {
        if state.state == ChainLifecycleState::Closed {
            return Err(ProgressError::ChainClosed {
                decision_chain_id: state.decision_chain_id.clone(),
            });
        }
        let removed_from_reserved = state
            .reserved_invocation_ids
            .remove(&completion.invocation_id);
        if removed_from_reserved || completion.release_reservation {
            state.reserved_turns = state.reserved_turns.saturating_sub(1);
        }
        state.cumulative_turns = state.cumulative_turns.saturating_add(1);
        state.cumulative_cost_micros = state
            .cumulative_cost_micros
            .saturating_add(completion.cost_micros);

        let mut outcome = TurnCompletionOutcome {
            progressed: false,
            rearmed: false,
            threshold_reached: false,
            stalled_notice: None,
        };

        if let Some(progress) = completion.progress.as_ref()
            && matches!(
                apply_admissible_progress_inner(state, progress),
                ProgressApplicationOutcome::Applied { rearmed } if {
                    outcome.rearmed = rearmed;
                    true
                }
            )
        {
            outcome.progressed = true;
            return Ok(outcome);
        }

        state.consecutive_turns = state.consecutive_turns.saturating_add(1);
        let in_flight_or_counted = state.consecutive_turns.saturating_add(state.reserved_turns);
        outcome.threshold_reached = in_flight_or_counted >= self.max_no_progress_turns;
        if state.state == ChainLifecycleState::Stalled {
            outcome.stalled_notice = Some(DecisionStalledNotice {
                decision_chain_id: state.decision_chain_id.clone(),
                reason_code: "NO_PROGRESS_LIMIT".to_owned(),
                consecutive_turns: state.consecutive_turns,
                cumulative_turns: state.cumulative_turns,
                cumulative_cost_micros: state.cumulative_cost_micros,
                max_no_progress_turns: self.max_no_progress_turns,
                newly_stalled: false,
            });
        }
        state.revision = state.revision.next();
        Ok(outcome)
    }

    /// Applique une progression admissible ou un réarmement humain hors tour d'invocation.
    ///
    /// Remet `consecutive_turns` à `0` tout en préservant `cumulative_turns` et `cumulative_cost_micros`.
    ///
    /// # Errors
    /// Retourne [`ProgressError::ChainClosed`] si la chaîne est déjà `closed`.
    pub fn apply_admissible_progress(
        &self,
        state: &mut ChainState,
        progress: &AdmissibleProgress,
    ) -> Result<ProgressApplicationOutcome, ProgressError> {
        if state.state == ChainLifecycleState::Closed {
            return Err(ProgressError::ChainClosed {
                decision_chain_id: state.decision_chain_id.clone(),
            });
        }
        Ok(apply_admissible_progress_inner(state, progress))
    }

    /// Coalesce les logs ordinaires sans jamais supprimer les demandes urgentes ni réarmer le compteur.
    #[must_use]
    pub fn coalesce_wakeups(events: &[WakeupEventRef]) -> CoalescedWakeupBatch {
        let mut batch = CoalescedWakeupBatch::default();
        let mut seen_urgent = BTreeSet::new();
        let mut seen_logs = BTreeSet::new();
        for ev in events {
            if ev.kind.is_urgent() {
                if seen_urgent.insert(ev.event_id.clone()) {
                    batch.urgent_event_ids.push(ev.event_id.clone());
                }
            } else if seen_logs.insert(ev.event_id.clone()) {
                batch.coalesced_log_event_ids.push(ev.event_id.clone());
            }
        }
        batch.requires_immediate_wake = !batch.urgent_event_ids.is_empty();
        batch
    }
}

fn apply_admissible_progress_inner(
    state: &mut ChainState,
    progress: &AdmissibleProgress,
) -> ProgressApplicationOutcome {
    if state.last_progress_event_id.as_deref() == Some(progress.event_id.as_str()) {
        return ProgressApplicationOutcome::AlreadyApplied;
    }
    if !progress.kind.is_admissible() {
        return ProgressApplicationOutcome::IgnoredNonAdmissible;
    }
    state.consecutive_turns = 0;
    state.last_progress_event_id = Some(progress.event_id.clone());
    let rearmed = if state.state == ChainLifecycleState::Stalled {
        state.state = ChainLifecycleState::Open;
        true
    } else {
        false
    };
    state.revision = state.revision.next();
    ProgressApplicationOutcome::Applied { rearmed }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_chain() -> ChainState {
        ChainState {
            decision_chain_id: "chain-1".to_owned(),
            policy_version: DEFAULT_POLICY_VERSION.to_owned(),
            consecutive_turns: 0,
            cumulative_turns: 0,
            reserved_turns: 0,
            cumulative_cost_micros: 0,
            last_progress_event_id: None,
            state: ChainLifecycleState::Open,
            revision: Revision::INITIAL,
            reserved_invocation_ids: BTreeSet::new(),
        }
    }

    #[test]
    fn default_eight_turn_limit_coalesces_alternation_redelivery_and_stalls_on_ninth() {
        let policy = Policy::default();
        assert_eq!(policy.max_no_progress_turns(), 8);
        let mut chain = fresh_chain();

        for i in 1_u128..=8 {
            let inv = InvocationId::from_u128(i);
            let level = if i % 2 == 1 {
                AgentLevel::NPlus1
            } else {
                AgentLevel::NPlus2
            };
            let req = TurnReservationRequest {
                invocation_id: inv,
                leader_level: level,
            };
            assert_eq!(
                policy.try_reserve_turn(&mut chain, &req).unwrap(),
                TurnReservationOutcome::Reserved
            );
            // Redelivery of same invocation does NOT double reserve!
            assert_eq!(
                policy.try_reserve_turn(&mut chain, &req).unwrap(),
                TurnReservationOutcome::AlreadyReserved
            );
            let done = policy
                .finish_turn(
                    &mut chain,
                    &TurnCompletion {
                        invocation_id: inv,
                        release_reservation: true,
                        cost_micros: 1_500,
                        progress: None,
                    },
                )
                .unwrap();
            assert!(!done.progressed);
            assert!(!done.rearmed);
            assert!(done.stalled_notice.is_none());
            if i < 8 {
                assert!(!done.threshold_reached);
            } else {
                assert!(done.threshold_reached);
            }
        }

        assert_eq!(chain.consecutive_turns, 8);
        assert_eq!(chain.cumulative_turns, 8);
        assert_eq!(chain.cumulative_cost_micros, 12_000);
        assert_eq!(chain.state, ChainLifecycleState::Open);

        // 9th turn attempt MUST stall immediately without reservation.
        let inv9 = InvocationId::from_u128(9);
        let ninth = policy
            .try_reserve_turn(
                &mut chain,
                &TurnReservationRequest {
                    invocation_id: inv9,
                    leader_level: AgentLevel::NPlus1,
                },
            )
            .unwrap();
        assert!(matches!(
            ninth,
            TurnReservationOutcome::Stalled(DecisionStalledNotice {
                newly_stalled: true,
                ..
            })
        ));
        assert_eq!(chain.state, ChainLifecycleState::Stalled);
        assert_eq!(chain.reserved_turns, 0);
        assert_eq!(chain.cumulative_cost_micros, 12_000);
    }

    #[test]
    fn admissible_progress_rearms_consecutive_without_resetting_cumulative_cost() {
        let policy = Policy::new(8).unwrap();
        let mut chain = fresh_chain();
        for i in 1_u128..=5 {
            let inv = InvocationId::from_u128(i);
            policy
                .try_reserve_turn(
                    &mut chain,
                    &TurnReservationRequest {
                        invocation_id: inv,
                        leader_level: AgentLevel::NPlus1,
                    },
                )
                .unwrap();
            policy
                .finish_turn(
                    &mut chain,
                    &TurnCompletion {
                        invocation_id: inv,
                        release_reservation: true,
                        cost_micros: 2_000,
                        progress: Some(AdmissibleProgress {
                            event_id: format!("ev-{}", 100 + i),
                            kind: ProgressKind::MessageOrParaphrase,
                        }),
                    },
                )
                .unwrap();
        }
        // Messages/paraphrases never reset consecutive_turns!
        assert_eq!(chain.consecutive_turns, 5);
        assert_eq!(chain.cumulative_turns, 5);
        assert_eq!(chain.cumulative_cost_micros, 10_000);

        let progress_ev = "ev-9001".to_owned();
        let inv6 = InvocationId::from_u128(6);
        policy
            .try_reserve_turn(
                &mut chain,
                &TurnReservationRequest {
                    invocation_id: inv6,
                    leader_level: AgentLevel::NPlus2,
                },
            )
            .unwrap();
        let out = policy
            .finish_turn(
                &mut chain,
                &TurnCompletion {
                    invocation_id: inv6,
                    release_reservation: true,
                    cost_micros: 3_000,
                    progress: Some(AdmissibleProgress {
                        event_id: progress_ev.clone(),
                        kind: ProgressKind::StepTransitionWithEvidence,
                    }),
                },
            )
            .unwrap();
        assert!(out.progressed);
        assert_eq!(chain.consecutive_turns, 0);
        assert_eq!(chain.cumulative_turns, 6);
        assert_eq!(chain.cumulative_cost_micros, 13_000);
        assert_eq!(chain.last_progress_event_id, Some(progress_ev.clone()));

        // Duplicate application of the exact same event_id does not re-apply cleanly.
        assert_eq!(
            policy
                .apply_admissible_progress(
                    &mut chain,
                    &AdmissibleProgress {
                        event_id: progress_ev,
                        kind: ProgressKind::StepTransitionWithEvidence,
                    }
                )
                .unwrap(),
            ProgressApplicationOutcome::AlreadyApplied
        );
    }

    #[test]
    fn coalesces_logs_while_preserving_urgent_wakeups() {
        let log1 = "ev-log-1".to_owned();
        let msg = "ev-msg-2".to_owned();
        let log2 = "ev-log-3".to_owned();
        let batch = Policy::coalesce_wakeups(&[
            WakeupEventRef {
                event_id: log1.clone(),
                kind: WakeupEventKind::OrdinaryLog,
                coalescing_key: Some("logs".to_owned()),
            },
            WakeupEventRef {
                event_id: msg.clone(),
                kind: WakeupEventKind::HumanMessage,
                coalescing_key: None,
            },
            WakeupEventRef {
                event_id: log2.clone(),
                kind: WakeupEventKind::OrdinaryLog,
                coalescing_key: Some("logs".to_owned()),
            },
        ]);
        assert!(batch.requires_immediate_wake);
        assert_eq!(batch.urgent_event_ids, vec![msg]);
        assert_eq!(batch.coalesced_log_event_ids, vec![log1, log2]);
    }
}
