// Signature help for Lua's builtins, read off the hover table's signatures. No Monaco here, so it tests without a browser.

/** The builtin call the cursor is in: its name and which argument. */
export function builtinCall(before: string): { name: string; argument: number } | undefined {
  let depth = 0;
  let argument = 0;
  for (let i = before.length - 1; i >= 0; i--) {
    const ch = before[i];
    if (ch === ")") depth++;
    else if (ch === "(") {
      if (depth === 0) {
        const name = /([\w.]+[:.]\w+|\w+)\s*$/.exec(before.substring(0, i));
        return name ? { name: name[1]!, argument } : undefined;
      }
      depth--;
    } else if (ch === "," && depth === 0) argument++;
  }
  return undefined;
}

/** The parameters in a signature's parentheses, `[optional]` brackets dropped. */
export function signatureParams(signature: string): string[] {
  const inner = /\(([^)]*)\)/.exec(signature)?.[1]?.trim();
  if (!inner) return [];
  const params: string[] = [];
  let current = "";
  let depth = 0;
  for (const ch of inner) {
    if (ch === "[") depth++;
    else if (ch === "]") depth--;
    else if (ch === "," && depth === 0) {
      params.push(current.trim());
      current = "";
      continue;
    }
    current += ch;
  }
  if (current.trim()) params.push(current.trim());
  return params.map((p) => p.replace(/^\[?\s*/, "").replace(/\s*\]?\s*$/, ""));
}
