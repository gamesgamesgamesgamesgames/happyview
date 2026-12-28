/** The text to show for an error body: a 429's message says which budget ran out and when to retry, so it is shown in place of the error name. An internal error carries the id its log line is under. */
export function errorMessage(body: {
  error?: unknown;
  message?: unknown;
  correlationId?: unknown;
}): string | undefined {
  if (body.error === "RateLimited" && typeof body.message === "string") {
    return body.message;
  }
  if (typeof body.error !== "string") return undefined;
  return typeof body.correlationId === "string"
    ? `${body.error} (${body.correlationId})`
    : body.error;
}
