// SPDX-License-Identifier: Apache-2.0
import { expect, it } from "vitest";
import { parseOptionalMicros } from "../components/workflows/guidedSetupViews";

it.each(["0.99999999999999999", "1000000.00000000001", "9007199254740990.5"])(
  "refuse la fraction %s avant son arrondi à un entier",
  (raw) => {
    expect(parseOptionalMicros(raw).ok).toBe(false);
  },
);

it("préserve le champ absent, zéro et le dernier entier sûr en micro-USD", () => {
  expect(parseOptionalMicros(" ")).toEqual({ ok: true, value: null });
  expect(parseOptionalMicros(" 0000 ")).toEqual({ ok: true, value: 0 });
  expect(parseOptionalMicros("9007199254740991")).toEqual({
    ok: true,
    value: Number.MAX_SAFE_INTEGER,
  });
  expect(parseOptionalMicros("9007199254740992").ok).toBe(false);
  expect(parseOptionalMicros("-1").ok).toBe(false);
});
