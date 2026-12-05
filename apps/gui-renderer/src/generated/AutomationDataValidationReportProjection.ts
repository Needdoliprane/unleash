// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-protocol (ts-rs).
// Ne pas modifier manuellement.

import type { AutomationDataValidationBinding } from "./AutomationDataValidationBinding";

export type AutomationDataValidationReportProjection = { 
/**
 * Version de cette projection, actuellement 1.
 */
schema_version: number, 
/**
 * Identifiant natif exact du rapport, sans conversion en UUID.
 */
evaluation_report_id: string, 
/**
 * Type réel du sujet, vérifié `automation_data_revision` à la lecture.
 */
subject_kind: string, 
/**
 * Révision de données effectivement liée au rapport.
 */
subject_id: string, 
/**
 * Juge natif qualifié pour la validation CSV.
 */
judge_policy: string, 
/**
 * Verdict natif conservé sans convertir un verdict négatif en corruption.
 */
result: string, 
/**
 * Digest RFC 8785 du `required_checks` COMPLET stocké, pas de ce résumé.
 */
content_hash: string, 
/**
 * Horodatage réel du rapport.
 */
created_at_ms: number, 
/**
 * Liaison minimale validée, sans exposer les contrôles source.
 */
validated_binding: AutomationDataValidationBinding, };
