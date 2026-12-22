// SPDX-License-Identifier: Apache-2.0
// Mandat M256 (Codex #2 — parcours/integration/Unleash/produit.patch) :
// - SNC-010 : parseCsvSchemaJson normalise (trim) row_id_column comme les noms de colonnes.
// - C2REP-11 / FIAB-591 : parseCsvRecords et serializeCsvTable préservent une cellule vide sur une ligne à 1 colonne.
// - C2REP-12 / FIAB-922 : validateCellByType aligne le domaine entier signé 64 bits (avec signe + explicite) sur Rust parse_i64_strict.
import { describe, expect, it } from "vitest";
import {
  parseCsvSchemaJson,
  parseCsvText,
  serializeCsvTable,
  validateCsvTable,
  type CsvColumnType,
} from "../ipc/csvEditor";

describe("Mandat M256 (Codex #2) — csvEditor (SNC-010, C2REP-11/FIAB-591, C2REP-12/FIAB-922)", () => {
  it("SNC-010: parseCsvSchemaJson supprime les espaces autour de row_id_column et aligne la validation avec le nom de colonne", () => {
    const schema = parseCsvSchemaJson(
      JSON.stringify({
        row_id_column: "  sku  ",
        columns: [
          { name: "  sku  ", column_type: "identifier_string", required: false, unique: false },
          { name: "label", column_type: "text", required: false, unique: false },
        ],
      }),
    );
    expect(schema).not.toBeNull();
    expect(schema?.row_id_column).toBe("sku");

    // Une table valide avec clés distinctes passe sans erreur.
    expect(validateCsvTable(parseCsvText("sku,label\nA,pomme\nB,poire\n"), schema)).toEqual([]);

    // Doublon sur row_id_column détecté grâce au trim cohérent.
    const dupIssues = validateCsvTable(parseCsvText("sku,label\nA,pomme\nA,poire\n"), schema);
    expect(dupIssues.length).toBeGreaterThan(0);

    // Un row_id_column composé uniquement d'espaces devient null.
    const blankSchema = parseCsvSchemaJson(
      JSON.stringify({
        row_id_column: "   ",
        columns: [{ name: "label", column_type: "text", required: false, unique: false }],
      }),
    );
    expect(blankSchema?.row_id_column).toBeNull();
  });

  it("C2REP-11 / FIAB-591: parseCsvText et serializeCsvTable préservent une cellule vide sur une ligne à une colonne (y compris en fin de flux)", () => {
    const original = { headers: ["note"], rows: [["alpha"], [""], ["omega"], [""]] };
    const serialized = serializeCsvTable(original, ",");
    expect(serialized).toBe('note\nalpha\n""\nomega\n""\n');
    expect(parseCsvText(serialized, ",")).toEqual(original);

    // Fin de fichier sans saut de ligne final après une cellule vide citée.
    expect(parseCsvText('note\nalpha\n""', ",")).toEqual({
      headers: ["note"],
      rows: [["alpha"], [""]],
    });

    // Même comportement avec séparateur point-virgule.
    const serializedSemi = serializeCsvTable(original, ";");
    expect(parseCsvText(serializedSemi, ";")).toEqual(original);
  });

  it("C2REP-12 / FIAB-922: validateCellByType s'aligne sur le domaine signé i64 de parse_i64_strict (signe + inclus et bornes 64 bits exactes)", () => {
    const cases: ReadonlyArray<readonly [CsvColumnType, string, boolean]> = [
      ["positive_quantity", "+1", true],
      ["positive_quantity", "+9223372036854775807", true],
      ["positive_quantity", "9223372036854775808", false],
      ["positive_quantity", "+0", false],
      ["positive_quantity", "-9223372036854775809", false],
      ["non_negative_integer", "+0", true],
      ["non_negative_integer", "+9223372036854775807", true],
      ["non_negative_integer", "9223372036854775808", false],
      ["non_negative_integer", "-1", false],
      ["non_negative_integer", "-9223372036854775809", false],
      ["integer_minor_units", "+42", true],
      ["integer_minor_units", "+9223372036854775807", true],
      ["integer_minor_units", "-9223372036854775808", true],
      ["integer_minor_units", "9223372036854775808", false],
      ["integer_minor_units", "-9223372036854775809", false],
      ["integer_minor_units", "++42", false],
      ["integer_minor_units", "12.3", false],
    ];

    for (const [columnType, raw, expectedValid] of cases) {
      const issues = validateCsvTable(parseCsvText(`v\n${raw}\n`, ","), {
        columns: [{ name: "v", column_type: columnType, required: true, unique: false }],
      });
      expect(issues.length === 0, `${columnType}(${raw})`).toBe(expectedValid);
    }
  });
});
