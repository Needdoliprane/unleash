// SPDX-License-Identifier: Apache-2.0
//! Règles pures d'orchestration hiérarchique (`F004`, `ADR-12`, `INV-015`).
//!
//! Exporte les quatre vérificateurs purs sans E/S :
//! - [`hierarchy`] : limites strictes à 3 niveaux (`N+2` / `N+1` / `N`), owner unique, absence de cycles ;
//! - [`decision`] : validation d'autorité, révision, digest/disponibilité d'evidence bundle, epoch et budget ;
//! - [`progress`] : politique bornée `max_no_progress_turns` (8 par défaut), coalescence et `DecisionStalled` ;
//! - [`closure`] : clôture `mechanical`, `human` ou `owner_agent`.

pub mod closure;
pub mod decision;
pub mod hierarchy;
pub mod progress;

pub use closure::{
    CheckedClosure, ClosureCheckInput, ClosureDecider, ClosureError, ClosureSubjectKind,
    ClosureVerdictKind,
};
pub use decision::{
    BudgetConstraintCheck, DecisionAuthority, DecisionError, DecisionProposal, EvidenceBundleCheck,
    ReducedDecision, SubjectLifecycle,
};
pub use hierarchy::{
    AgentNode, CheckedHierarchy, CreatorAuthority, EffectiveMissionOwner, HierarchyError,
    HierarchyMutation, MAX_HIERARCHY_LEVELS, MissionOwnershipSpec, level_rank, parse_level,
};
pub use progress::{
    AdmissibleProgress, ChainLifecycleState, ChainState, CoalescedWakeupBatch,
    DEFAULT_MAX_NO_PROGRESS_TURNS, DEFAULT_POLICY_VERSION, DecisionStalledNotice,
    MAX_NO_PROGRESS_TURNS, MIN_NO_PROGRESS_TURNS, Policy as DecisionProgressPolicy,
    ProgressApplicationOutcome, ProgressError, ProgressKind, TurnCompletion, TurnCompletionOutcome,
    TurnReservationOutcome, TurnReservationRequest, WakeupEventKind, WakeupEventRef,
};
