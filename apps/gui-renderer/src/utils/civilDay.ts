// SPDX-License-Identifier: Apache-2.0

/**
 * Local civil day index (days since Unix epoch in the local timezone).
 * Comparing two timestamps via `civilDayIndex(a) - civilDayIndex(b)` remains
 * invariant across midnight boundaries and DST transitions.
 */
export function civilDayIndex(ms: number): number {
  const date = new Date(ms);
  return Math.floor((ms - date.getTimezoneOffset() * 60_000) / 86_400_000);
}
