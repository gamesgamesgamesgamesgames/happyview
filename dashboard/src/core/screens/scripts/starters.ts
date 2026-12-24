type Kind = "job" | "recordEvent" | "trigger";
export type Starters = Record<string, Partial<Record<Kind, string>>>;

const KINDS: Record<string, Kind> = { job: "job", "record-event": "recordEvent", trigger: "trigger" };

/** The starters by language, from `./starters/<language>/<stem>.<ext>` paths. Lua's query and procedure files aren't form starters. */
export function startersFrom(files: Record<string, string>): Starters {
  const out: Starters = {};
  for (const [path, body] of Object.entries(files)) {
    const [language, file] = path.split("/").slice(-2);
    const kind = KINDS[file?.split(".")[0] ?? ""];
    if (!language || !kind) continue;
    (out[language] ??= {})[kind] = body;
  }
  return out;
}

/** The body a new script starts with: by how its trigger reads the return value. Empty for a language with no starters here. */
export function starterFor(starters: Starters, trigger: string, language: string): string {
  const own = starters[language];
  if (!own) return "";
  if (trigger === "job.run") return own.job ?? "";
  if (trigger.startsWith("record.")) return own.recordEvent ?? "";
  return own.trigger ?? "";
}

/** Whether a body is empty or still a starter in any language, so changing the trigger or language may replace it. */
export const isStarter = (starters: Starters, body: string): boolean => body === "" || Object.values(starters).some((own) => Object.values(own).includes(body));
