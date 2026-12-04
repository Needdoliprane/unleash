// SPDX-License-Identifier: Apache-2.0
import { describe, expect, it } from "vitest";
import { parseCsvText } from "../ipc/csvEditor";

describe("CSV-002 — CR isolé hors champ cité", () => {
  it.each([",", ";"] as const)("refuse CR nu hors champ cité, séparateur %s", (separator) => {
    expect(() => parseCsvText(`id${separator}qty\r0012${separator}1\n`, separator)).toThrow(/CR/i);
  });
  it("refuse CR nu après le guillemet fermant", () => {
    expect(() => parseCsvText('id,qty\n"0012"\r1,2\n')).toThrow(/CR/i);
  });
});
