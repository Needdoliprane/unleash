// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-protocol (ts-rs).
// Ne pas modifier manuellement.

import type { ConversationTurnState } from "./ConversationTurnState";

export type ConversationAssistantTurn = { 
/**
 * Stable turn identity.
 */
turn_id: string, 
/**
 * Human message that caused this turn.
 */
message_id: string, 
/**
 * Assistant message published after an observed-success receipt.
 */
response_message_id?: string | null, 
/**
 * Genuine invocation sharing the global execution pool.
 */
invocation_id: string, 
/**
 * Physical attempt allocated by the admission writer.
 */
attempt_id?: string | null, 
/**
 * Current durable lifecycle.
 */
state: ConversationTurnState, 
/**
 * Closed reason suitable for localized presentation.
 */
reason?: string | null, 
/**
 * Exact provider profile requested by the user.
 */
profile_id: string, 
/**
 * Exact retained profile version.
 */
profile_version: number, 
/**
 * Exact selected model.
 */
model_id: string, 
/**
 * Required locality, never a placement assertion.
 */
data_locality: "local_only" | "approved_remote", 
/**
 * Placement actually observed by the daemon.
 */
observed_locality?: "local_only" | "approved_remote" | null, 
/**
 * Time of admission.
 */
started_at_ms?: number | null, 
/**
 * Time of the terminal observation.
 */
finished_at_ms?: number | null, 
/**
 * Measured duration from admission to terminal observation.
 */
latency_ms?: number | null, 
/**
 * Native input counter, absent when unreported.
 */
input_tokens?: number | null, 
/**
 * Native output counter, absent when unreported.
 */
output_tokens?: number | null, };
