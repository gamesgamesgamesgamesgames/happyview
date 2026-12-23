/** The text to show for an error body: a 429's message says which budget ran out and when to retry, so it is shown in place of the error name. */
export function errorMessage(body: {
  error?: unknown;
  message?: unknown;
}): string | undefined {
  if (body.error === "RateLimited" && typeof body.message === "string") {
    return body.message;
  }
  return typeof body.error === "string" ? body.error : undefined;
}
