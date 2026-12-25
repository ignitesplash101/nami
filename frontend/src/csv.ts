import { slugify } from "./format";

export type CsvCell = string | number | null | undefined;
export interface CsvBundleFile {
  filename: string;
  headers: string[];
  rows: CsvCell[][];
}

// Spreadsheet formula-injection guard (OWASP): TEXT cells starting with (or whose
// trimmed start begins with) `=`, `+`, `-`, `@` or control whitespace (`\t`, `\r`, `\n`)
// get a leading apostrophe so spreadsheet apps treat them as literals. Number-typed
// cells stay raw — negative decimals like -0.0612 remain machine-parseable.
const FORMULA_PREFIXES = ["=", "+", "-", "@", "\t", "\r", "\n"];

export function csvEscape(field: string): string {
  if (/[",\r\n]/.test(field)) {
    return `"${field.replace(/"/g, '""')}"`;
  }
  return field;
}

function guardTextCell(value: string): string {
  const trimmed = value.trimStart();
  const dangerous =
    FORMULA_PREFIXES.some((prefix) => value.startsWith(prefix)) ||
    (trimmed.length > 0 && FORMULA_PREFIXES.some((prefix) => trimmed.startsWith(prefix)));
  return dangerous ? `'${value}` : value;
}

export function toCsv(headers: string[], rows: CsvCell[][]): string {
  const renderCell = (cell: CsvCell): string => {
    if (cell == null) return "";
    if (typeof cell === "number") return Number.isFinite(cell) ? String(cell) : "";
    return csvEscape(guardTextCell(cell));
  };
  const lines = [headers.map((header) => csvEscape(guardTextCell(header))).join(",")];
  for (const row of rows) {
    lines.push(row.map(renderCell).join(","));
  }
  return lines.join("\r\n");
}

export function csvFilename(
  portfolio: string,
  scenario: string,
  date: string,
  table: string
): string {
  return `nami_${slugify(portfolio)}_${slugify(scenario)}_${date}_${table}.csv`;
}

export function downloadCsv(filename: string, headers: string[], rows: CsvCell[][]): void {
  // UTF-8 BOM (U+FEFF) so Excel detects the encoding (narratives/reasoning can
  // carry non-ASCII). Built via fromCharCode so no invisible char sits in source.
  const bom = String.fromCharCode(0xfeff);
  downloadText(filename, bom + toCsv(headers, rows), "text/csv;charset=utf-8");
}

export function downloadText(filename: string, content: string, mimeType: string): void {
  const url = URL.createObjectURL(new Blob([content], { type: mimeType }));
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  URL.revokeObjectURL(url);
}

export async function downloadCsvZip(filename: string, files: CsvBundleFile[]): Promise<void> {
  const { strToU8, zipSync } = await import("fflate");
  const bom = String.fromCharCode(0xfeff);
  const entries = Object.fromEntries(
    files.map((file) => [file.filename, strToU8(bom + toCsv(file.headers, file.rows))])
  );
  const zipped = zipSync(entries, { level: 6 });
  const bytes = zipped.buffer.slice(
    zipped.byteOffset,
    zipped.byteOffset + zipped.byteLength
  ) as ArrayBuffer;
  const blob = new Blob([bytes], { type: "application/zip" });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  URL.revokeObjectURL(url);
}
