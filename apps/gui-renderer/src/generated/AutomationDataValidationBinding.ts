// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-protocol (ts-rs).
// Ne pas modifier manuellement.

import type { AutomationDataValidationPolicy } from "./AutomationDataValidationPolicy";
import type { AutomationMode } from "./AutomationMode";

export type AutomationDataValidationBinding = { 
/**
 * Version du contrat des contrôles, actuellement 1.
 */
schema_version: number, 
/**
 * Version publiée exacte évaluée.
 */
automation_version_id: string, 
/**
 * Mode publié exact évalué.
 */
automation_mode: AutomationMode, 
/**
 * Politique effectivement appliquée par le validateur.
 */
model_policy: AutomationDataValidationPolicy, };
