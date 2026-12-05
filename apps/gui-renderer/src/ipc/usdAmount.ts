// SPDX-License-Identifier: Apache-2.0

/** Parses a plain USD form value without rounding fractional micros. */
export function usdToMicros(input: string): number | null {
  const match = input.trim().match(/^(\d+)(?:[.,](\d{1,6}))?$/u);
  if (!match) {
    return null;
  }
  const whole = Number(match[1]);
  const fraction = Number((match[2] ?? "").padEnd(6, "0"));
  const value = whole * 1_000_000 + fraction;
  return Number.isSafeInteger(value) ? value : null;
}
