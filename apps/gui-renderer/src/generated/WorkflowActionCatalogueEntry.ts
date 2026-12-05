// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-protocol (ts-rs).
// Ne pas modifier manuellement.

import type { WorkflowActionExecutionSupport } from "./WorkflowActionExecutionSupport";

export type WorkflowActionCatalogueEntry = { 
/**
 * Exact operation identifier from the publication authority.
 */
operation_id: string, 
/**
 * Exact available version, in the interoperable wire integer range.
 */
operation_version: number, 
/**
 * Qualification on the daemon's existing execution path.
 */
execution_support: WorkflowActionExecutionSupport, 
/**
 * Observed implementation restriction, present only for `unavailable`.
 */
unavailable_reason?: string, };
