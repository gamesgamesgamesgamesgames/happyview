/** A plugin this instance refuses, though it was read and checked fine. */
export const NOT_INSTALLABLE_HERE = "NotInstallableHere";

/** A plugin whose record scripts cover lexicons another source here holds a
 * different copy of. */
export const LEXICON_CONFLICT = "LexiconConflict";

/** Errors whose message says more than their name: a 429's names the budget
 * and when to retry, and a refused plugin's says why. */
const SHOWN_BY_MESSAGE: ReadonlySet<string> = new Set([
  "RateLimited",
  NOT_INSTALLABLE_HERE,
  LEXICON_CONFLICT,
]);

/** The text to show for an error body. An internal error carries the id its
 * log line is under. */
export function errorMessage(body: {
  error?: unknown;
  message?: unknown;
  correlationId?: unknown;
}): string | undefined {
  if (
    typeof body.error === "string" &&
    SHOWN_BY_MESSAGE.has(body.error) &&
    typeof body.message === "string"
  ) {
    return body.message;
  }
  if (typeof body.error !== "string") return undefined;
  return typeof body.correlationId === "string"
    ? `${body.error} (${body.correlationId})`
    : body.error;
}
