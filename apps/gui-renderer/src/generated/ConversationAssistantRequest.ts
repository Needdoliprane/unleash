// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-protocol (ts-rs).
// Ne pas modifier manuellement.

export type ConversationAssistantRequest = { 
/**
 * UUID of the configured provider profile.
 */
profile_id: string, 
/**
 * Exact configured profile version, never a floating preference.
 */
profile_version: number, 
/**
 * Required model policy. A forbidden request fails before any network.
 */
model_policy: "forbidden" | "allowed_bounded", 
/**
 * Output bound, default 512 tokens and maximum 4096.
 */
max_output_tokens?: number | null, 
/**
 * Total queue and execution deadline, default and maximum 60 seconds.
 */
timeout_ms?: number | null, };
