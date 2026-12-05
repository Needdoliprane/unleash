// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-protocol (ts-rs).
// Ne pas modifier manuellement.

import type { AgentGovernanceStatus } from "./AgentGovernanceStatus";
import type { ScopeKind } from "./ScopeKind";

export type AgentGovernanceProjection = { 
/**
 * Portée globale ou de projet.
 */
scope_kind: ScopeKind, 
/**
 * Projet UUID ou identifiant global.
 */
scope_id: string, 
/**
 * État observé de la restriction.
 */
status: AgentGovernanceStatus, 
/**
 * Révision CAS de `subject_suspensions`, zéro en l'absence de ligne.
 */
revision: number, 
/**
 * Justification enregistrée de la dernière transition.
 */
reason: string | null, 
/**
 * Propagation réellement constatée ou limitation locale.
 */
guard_propagation_state: string | null, };
