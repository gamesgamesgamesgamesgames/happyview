/** How pasted text breaks into items. Each list says which separators it takes. */
export type SplitOptions = { newlines?: boolean; commas?: boolean; spaces?: boolean; trim?: boolean };

/** Pasted text as items: split at the chosen separators, trimmed unless told not to, empties dropped. */
export function splitItems(text: string, { newlines = true, commas = true, spaces = true, trim = true }: SplitOptions = {}): string[] {
  const separators = [newlines ? "\\r?\\n" : null, commas ? "," : null, spaces ? "[ \\t]+" : null].filter(Boolean).join("|");
  const parts = separators ? text.split(new RegExp(separators)) : [text];
  return parts.map((part) => (trim ? part.trim() : part)).filter((part) => part.trim() !== "");
}

export const withTail = (next: string[]) => (next.length === 0 || next[next.length - 1]!.trim() !== "" ? [...next, ""] : next);

/**
 * One row typed into: the rest stay exactly where they were, an emptied row
 * included, so focus never lands on the next item (#88 re-review). Callers
 * keep these rows as state and take `itemsOf` only when they save.
 */
export function editRow(rows: string[], index: number, value: string): string[] {
  const next = [...rows];
  next[index] = value;
  return withTail(next);
}

/** The rows a list edits: its items, then one empty row to type the next into. */
export const rowsOf = (items: string[]): string[] => [...items, ""];
/** A list's items: its rows without the empty ones. */
export const itemsOf = (rows: string[], trim = true): string[] => rows.map((r) => (trim ? r.trim() : r)).filter((r) => r.trim() !== "");
