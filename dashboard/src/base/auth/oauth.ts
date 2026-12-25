import { HappyViewBrowserClient, type HappyViewBrowserClientOptions } from "@happyview/oauth-client-browser";
import { at } from "../root";

const LOOPBACK_HOSTS = new Set(["localhost", "127.0.0.1", "[::1]", "::1"]);

/** Where the authorization server sends the user back to. */
export const CALLBACK_PATH = "/callback";

export type OAuthConfig = {
  instanceUrl: string;
  clientKey: string;
  /** Off loopback: the https URL of this app's client metadata document. */
  clientId: string;
  scopes: string;
};

/**
 * Work out the OAuth client identity for wherever this app is served.
 *
 * Off-loopback: `client_id` is the https URL of the client metadata document,
 * which the authorization server fetches.
 *
 * On loopback it cannot be — a remote PDS has no route to your machine — so
 * AT Protocol defines a synthetic client id carrying the metadata inline:
 *
 *     http://localhost?scope=<scopes>&redirect_uri=<redirect>
 *
 * Two details this must get exactly right, both of which produce the same
 * opaque `invalid_client` from the PAR endpoint when wrong:
 *
 *  1. NO PATH. It is `http://localhost`, never `http://localhost/callback`.
 *     The SDK's `buildLoopbackClientId` derives one from the `location` it is
 *     given, so passing a callback path there yields an invalid client id.
 *  2. `scope` MUST be present, and must match the scopes requested.
 *
 * The redirect uses 127.0.0.1 rather than `localhost`: the two are different
 * origins to an authorization server, and the redirect registered here has to
 * be the one the browser actually lands on.
 */
export function oauthIdentity(config: Pick<OAuthConfig, "clientId" | "scopes">, location: Pick<Location, "hostname" | "port" | "origin">): { clientId: string; redirectUri: string } {
  const { hostname, port, origin } = location;
  if (LOOPBACK_HOSTS.has(hostname)) {
    const redirectUri = `http://127.0.0.1${port ? `:${port}` : ""}${at(CALLBACK_PATH)}`;
    const clientId = `http://localhost?scope=${encodeURIComponent(config.scopes)}&redirect_uri=${encodeURIComponent(redirectUri)}`;
    return { clientId, redirectUri };
  }
  if (!config.clientId) {
    throw new Error("No OAuth client id is configured. Off loopback it must be the https URL of this app's client metadata document.");
  }
  return { clientId: config.clientId, redirectUri: `${origin}${at(CALLBACK_PATH)}` };
}

export function createOAuthClient(
  config: OAuthConfig,
  extra: Pick<HappyViewBrowserClientOptions, "sessionHooks" | "ticketKeyProof"> = {},
): HappyViewBrowserClient {
  const { clientId, redirectUri } = oauthIdentity(config, window.location);
  return new HappyViewBrowserClient({
    instanceUrl: config.instanceUrl,
    clientId,
    clientKey: config.clientKey,
    redirectUri,
    scopes: config.scopes,
    ...extra,
  });
}
