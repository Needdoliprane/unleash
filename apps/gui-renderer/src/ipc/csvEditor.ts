// SPDX-License-Identifier: Apache-2.0

export type CsvColumnType =
  | "identifier_string"
  | "text"
  | "integer_minor_units"
  | "positive_quantity"
  | "non_negative_integer"
  | "currency_code";

export type CsvColumnRule = {
  readonly name: string;
  readonly column_type: CsvColumnType;
  readonly required: boolean;
  readonly unique: boolean;
};

export type CsvSchemaSpec = {
  readonly columns: readonly CsvColumnRule[];
  readonly row_id_column?: string | null;
};

export type ParsedCsvTable = {
  readonly headers: string[];
  readonly rows: string[][];
};

export type CsvCellIssue = {
  readonly rowIndex: number;
  readonly colIndex: number;
  readonly columnName: string;
  readonly value: string;
  readonly reason: string;
};

export const DEFAULT_CSV_SCHEMA: CsvSchemaSpec = {
  columns: [
    { name: "id", column_type: "identifier_string", required: true, unique: true },
    { name: "qty", column_type: "positive_quantity", required: true, unique: false },
  ],
  row_id_column: "id",
};

function parseCsvRecords(raw: string, separator: "," | ";"): string[][] {
  const records: string[][] = [];
  let currentRow: string[] = [];
  let currentField = "";
  let inQuotes = false;

  for (let i = 0; i < raw.length; i += 1) {
    const ch = raw.charAt(i);
    if (inQuotes) {
      if (ch === '"') {
        if (raw[i + 1] === '"') {
          currentField += '"';
          i += 1;
        } else {
          inQuotes = false;
        }
      } else {
        currentField += ch;
      }
      continue;
    }

    if (ch === '"' && currentField.length === 0) {
      inQuotes = true;
    } else if (ch === separator) {
      currentRow.push(currentField);
      currentField = "";
    } else if (ch === "\r" || ch === "\n") {
      if (ch === "\r" && raw[i + 1] === "\n") {
        i += 1;
      }
      currentRow.push(currentField);
      currentField = "";
      if (currentRow.some((cell) => cell.length > 0) || currentRow.length > 1) {
        records.push(currentRow);
      }
      currentRow = [];
    } else {
      currentField += ch;
    }
  }

  if (inQuotes) {
    throw new Error("Guillemets CSV non refermés (syntaxe RFC 4180 invalide).");
  }
  if (currentField.length > 0 || currentRow.length > 0) {
    currentRow.push(currentField);
    if (currentRow.some((cell) => cell.length > 0) || currentRow.length > 1) {
      records.push(currentRow);
    }
  }
  return records;
}

export function parseCsvText(raw: string, separator: "," | ";" = ","): ParsedCsvTable {
  const cleaned = raw.startsWith("\uFEFF") ? raw.slice(1) : raw;
  const records = parseCsvRecords(cleaned, separator);
  if (records.length === 0) {
    throw new Error("Fichier CSV vide : ligne d'en-tête requise.");
  }
  const [headerRow, ...dataRows] = records;
  const headers = (headerRow ?? []).map((h) => h.trim());
  if (headers.length === 0 || headers.some((h) => h.length === 0)) {
    throw new Error("En-tête CSV invalide : nom de colonne vide.");
  }
  const rows = dataRows.map((row) =>
    headers.map((_, idx) => {
      const cell = row[idx];
      return cell ?? "";
    }),
  );
  return { headers, rows };
}

function escapeCsvCell(value: string, separator: "," | ";"): string {
  if (
    value.includes(separator) ||
    value.includes('"') ||
    value.includes("\n") ||
    value.includes("\r")
  ) {
    return `"${value.replace(/"/g, '""')}"`;
  }
  return value;
}

export function serializeCsvTable(table: ParsedCsvTable, separator: "," | ";" = ","): string {
  const lines = [
    table.headers.map((h) => escapeCsvCell(h, separator)).join(separator),
    ...table.rows.map((row) =>
      table.headers.map((_, idx) => escapeCsvCell(row[idx] ?? "", separator)).join(separator),
    ),
  ];
  return `${lines.join("\n")}\n`;
}

export function parseCsvSchemaJson(raw: string): CsvSchemaSpec | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return null;
  }
  const parsed: unknown = JSON.parse(trimmed);
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    throw new Error("Schéma CSV invalide : objet JSON attendu.");
  }
  const rec = parsed as Record<string, unknown>;
  if (!Array.isArray(rec.columns)) {
    throw new Error("Schéma CSV invalide : champ columns attendu.");
  }
  const columns: CsvColumnRule[] = rec.columns.map((entry) => {
    if (typeof entry !== "object" || entry === null) {
      throw new Error("Définition de colonne CSV invalide.");
    }
    const c = entry as Record<string, unknown>;
    const name = typeof c.name === "string" ? c.name.trim() : "";
    const colType = typeof c.column_type === "string" ? c.column_type : "text";
    if (!name) {
      throw new Error("Nom de colonne manquant dans schema_ref.");
    }
    const validType: CsvColumnType =
      colType === "identifier_string" ||
      colType === "text" ||
      colType === "integer_minor_units" ||
      colType === "positive_quantity" ||
      colType === "non_negative_integer" ||
      colType === "currency_code"
        ? colType
        : "text";
    return {
      name,
      column_type: validType,
      required: c.required === true,
      unique: c.unique === true,
    };
  });
  return {
    columns,
    row_id_column: typeof rec.row_id_column === "string" ? rec.row_id_column : null,
  };
}

function inferColumnTypeFromName(header: string): CsvColumnType {
  const lower = header.trim().toLowerCase();
  if (lower === "qty" || lower === "quantity" || lower === "quantite" || lower === "quantité") {
    return "positive_quantity";
  }
  if (lower === "count" || lower === "stock") {
    return "non_negative_integer";
  }
  if (lower === "amount" || lower === "amount_minor" || lower === "montant") {
    return "integer_minor_units";
  }
  if (lower === "currency" || lower === "devise") {
    return "currency_code";
  }
  if (lower === "id" || lower.endsWith("_id")) {
    return "identifier_string";
  }
  return "text";
}

function validateCellByType(value: string, columnType: CsvColumnType): string | null {
  const trimmed = value.trim();
  switch (columnType) {
    case "positive_quantity": {
      if (!/^-?\d+$/.test(trimmed)) {
        return `Quantité entière attendue (« ${value} » invalide).`;
      }
      const parsed = Number.parseInt(trimmed, 10);
      if (!Number.isSafeInteger(parsed) || parsed <= 0) {
        return `Quantité <= 0 interdite (« ${trimmed} ») : entier strictement positif (> 0) requis.`;
      }
      return null;
    }
    case "non_negative_integer": {
      if (!/^-?\d+$/.test(trimmed)) {
        return `Entier attendu (« ${value} » invalide).`;
      }
      const parsed = Number.parseInt(trimmed, 10);
      if (!Number.isSafeInteger(parsed) || parsed < 0) {
        return `Entier négatif interdit (« ${trimmed} ») : valeur >= 0 requise.`;
      }
      return null;
    }
    case "integer_minor_units": {
      if (!/^-?\d+$/.test(trimmed)) {
        return `Montant entier en unités mineures attendu (« ${value} » invalide).`;
      }
      return null;
    }
    case "currency_code": {
      if (!/^[A-Z]{3}$/.test(trimmed)) {
        return `Code devise ISO à 3 majuscules attendu (« ${value} »).`;
      }
      return null;
    }
    case "identifier_string":
    case "text":
      return null;
  }
}

export function validateCsvTable(
  table: ParsedCsvTable,
  schema: CsvSchemaSpec | null,
): CsvCellIssue[] {
  const issues: CsvCellIssue[] = [];
  const rulesByName = new Map<string, CsvColumnRule>();
  if (schema) {
    for (const rule of schema.columns) {
      rulesByName.set(rule.name, rule);
    }
  }
  const uniqueTracker = new Map<number, Set<string>>();

  for (let rowIndex = 0; rowIndex < table.rows.length; rowIndex += 1) {
    const row = table.rows[rowIndex] ?? [];
    for (let colIndex = 0; colIndex < table.headers.length; colIndex += 1) {
      const colName = table.headers[colIndex] ?? `col_${String(colIndex)}`;
      const cell = row[colIndex] ?? "";
      const rule = rulesByName.get(colName);
      const colType = rule ? rule.column_type : inferColumnTypeFromName(colName);

      if (rule?.required && cell.trim().length === 0) {
        issues.push({
          rowIndex,
          colIndex,
          columnName: colName,
          value: cell,
          reason: `Colonne « ${colName} » obligatoire : cellule vide.`,
        });
        continue;
      }

      if (cell.trim().length > 0) {
        const typeErr = validateCellByType(cell, colType);
        if (typeErr) {
          issues.push({
            rowIndex,
            colIndex,
            columnName: colName,
            value: cell,
            reason: typeErr,
          });
        }
      }

      if (rule?.unique) {
        let seen = uniqueTracker.get(colIndex);
        if (!seen) {
          seen = new Set<string>();
          uniqueTracker.set(colIndex, seen);
        }
        const key = cell.trim();
        if (key && seen.has(key)) {
          issues.push({
            rowIndex,
            colIndex,
            columnName: colName,
            value: cell,
            reason: `Doublon détecté sur la colonne unique « ${colName} » (« ${key} »).`,
          });
        } else if (key) {
          seen.add(key);
        }
      }
    }
  }
  return issues;
}

export function buildSchemaFromTable(table: ParsedCsvTable): CsvSchemaSpec {
  const hasId = table.headers.some((h) => h.trim().toLowerCase() === "id");
  return {
    columns: table.headers.map((name) => {
      const colType = inferColumnTypeFromName(name);
      return {
        name,
        column_type: colType,
        required: colType === "identifier_string" || colType === "positive_quantity",
        unique: name.trim().toLowerCase() === "id",
      };
    }),
    row_id_column: hasId
      ? (table.headers.find((h) => h.trim().toLowerCase() === "id") ?? null)
      : null,
  };
}
