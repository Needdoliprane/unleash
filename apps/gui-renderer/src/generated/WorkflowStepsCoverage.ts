// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-protocol (ts-rs).
// Ne pas modifier manuellement.

import type { WorkflowStepsCoverageStatus } from "./WorkflowStepsCoverageStatus";

export type WorkflowStepsCoverage = { 
/**
 * Whether every durable activation of this run was included.
 */
status: WorkflowStepsCoverageStatus, 
/**
 * Fixed maximum size of the activation projection.
 */
limit: number, };
