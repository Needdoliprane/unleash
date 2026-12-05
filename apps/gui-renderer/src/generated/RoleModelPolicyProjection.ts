// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-protocol (ts-rs).
// Ne pas modifier manuellement.

import type { RoleModelPolicyRef } from "./RoleModelPolicyRef";

export type RoleModelPolicyProjection = { 
/**
 * Politique versionnée de référence.
 */
policy_ref: RoleModelPolicyRef, 
/**
 * Capacités demandées par le rôle.
 */
required_capabilities: Array<string>, 
/**
 * Le rôle permet un repli sous réserve des autres politiques applicables.
 */
fallback_allowed: boolean, };
