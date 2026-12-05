// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-protocol (ts-rs).
// Ne pas modifier manuellement.

export type WorkflowStepProjection = { 
/**
 * Durable activation identity, also used by workers, actions and tasks.
 */
step_id: string, 
/**
 * Node identity in the exact workflow definition engaged by the run.
 */
definition_node_id: string, 
/**
 * Durable loop iteration owning this activation, when one exists.
 */
iteration_id?: string | null, 
/**
 * Canonical logical indices of the nested iterations.
 */
iteration_vector: Array<number>, 
/**
 * Logical step attempt, distinct from a process attempt.
 */
step_attempt: number, 
/**
 * State read from the durable activation, without inference from the run state.
 */
state: "ready" | "queued" | "running" | "waiting_evidence" | "awaiting_decision" | "blocked" | "succeeded" | "failed" | "cancelled", 
/**
 * Revision of this activation in the same snapshot as the run.
 */
revision: number, 
/**
 * Elapsed milliseconds between a retained start and finish of the same execution attempt.
 */
duration_ms?: number, 
/**
 * A broker action linked to this step is currently awaiting human approval.
 */
approval_required?: true, 
/**
 * Public code retained for a failure of this exact activation.
 */
failure_code?: string, };
