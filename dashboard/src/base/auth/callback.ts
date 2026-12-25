/**
 * Whether this page load is the OAuth callback coming back with a code: a
 * fresh sign-in, as opposed to a restored session.
 *
 * Read it before `getClient().init()`. Handling the callback clears the query
 * from the address bar before `init()` resolves, so asking afterwards always
 * says no. That is how a fresh sign-in once went unnoticed and syncAccount
 * never ran.
 */
export function isSignInCallback(search: string): boolean {
  const params = new URLSearchParams(search);
  return params.has("state") && params.has("code");
}
