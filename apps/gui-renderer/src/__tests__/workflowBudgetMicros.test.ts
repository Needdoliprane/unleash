// SPDX-License-Identifier: Apache-2.0
// T-F014-007. Conversion du montant saisi en unités entières, sans formateur d’affichage.
import { expect, it } from "vitest";
import { usdToMicros } from "../ipc/usdAmount";

it("conserve le dernier microdollar exact et sépare ses voisins", () => {
  expect(usdToMicros("9007199254.740990")).toBe(9007199254740990);
  expect(usdToMicros(" 9007199254,740991 ")).toBe(Number.MAX_SAFE_INTEGER);
  expect(usdToMicros("9007199254.740992"), "plafond entier du lecteur").toBeNull();
  expect(usdToMicros("9007199254,740993")).toBeNull();
  expect(usdToMicros("9".repeat(350))).toBeNull();
});
it("donne le même entier avec une virgule ou un point pour une plage traversant la limite", () => {
  const top = BigInt(Number.MAX_SAFE_INTEGER);
  const mismatches: string[] = [];
  for (let n = top - 512n; n <= top + 512n; n++) {
    const digits = String(n);
    for (const separator of [".", ","]) {
      const text = digits.slice(0, -6) + separator + digits.slice(-6);
      const answer = usdToMicros(text);
      if (n > top ? answer !== null : answer === null || BigInt(answer) !== n)
        mismatches.push(text);
    }
  }
  expect(mismatches).toEqual([]);
});
it("préserve zéro et les compléments à six chiffres, sans interpréter une notation scientifique", () => {
  expect(["000", "0,0", " 0.000000 ", "000.1", "1,002", "1,002007"].map(usdToMicros)).toEqual([
    0, 0, 0, 100000, 1002000, 1002007,
  ]);
  expect(["1e3", "1,", "0.0000009", "1 000,00", ".5", "+1", "1,2.3"].map(usdToMicros)).toEqual([
    null,
    null,
    null,
    null,
    null,
    null,
    null,
  ]);
});
