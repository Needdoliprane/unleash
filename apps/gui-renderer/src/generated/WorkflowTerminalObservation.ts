// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-protocol (ts-rs).
// Ne pas modifier manuellement.

import type { WorkflowTerminalEventType } from "./WorkflowTerminalEventType";

export type WorkflowTerminalObservation = { 
/**
 * Identity of the retained observation event.
 */
event_id: string, 
/**
 * Canonical event type.
 */
event_type: WorkflowTerminalEventType, 
/**
 * Node explicitly named by the retained terminal event.
 */
definition_node_id: string, 
/**
 * Run outcome explicitly retained in this event.
 */
state: "cancelled" | "succeeded" | "failed", 
/**
 * Timestamp at which the event was observed, in Unix milliseconds.
 */
observed_at_ms: number, 
/**
 * Aggregate revision carried by the observation event.
 */
revision: number, 
/**
 * Machine-readable code or reason retained by the terminal event.
 */
code?: string | null, 
/**
 * Inert diagnostic text retained by the terminal event.
 */
message?: string | null, };
