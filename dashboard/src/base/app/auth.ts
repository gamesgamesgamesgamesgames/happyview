import type { HappyViewBrowserClient, HappyViewSession } from "@happyview/oauth-client-browser";
import { AdminApiError } from "../../core/data/api";
import type { AdminRequest } from "../../core/data/happyview";
import { createOAuthClient } from "../auth/oauth";
import { createSession, type AuthProvider } from "../auth/session";
import type { DashboardConfig } from "../config";
import { ROOT } from "../root";
import { ADMIN_SCOPES } from "../scopes";

type Gated = { status: "signed-in"; session: HappyViewSession };

let config: DashboardConfig | undefined;
let client: HappyViewBrowserClient | undefined;

export function configure(next: DashboardConfig): void {
  config = next;
}

export function getClient(): HappyViewBrowserClient {
  if (!config) throw new Error("The dashboard has no configuration yet.");
  client ??= createOAuthClient({ ...config, scopes: ADMIN_SCOPES });
  return client;
}

/** Anyone signed in may try: the instance refuses an account that isn't one of its admins, screen by screen. */
const happyview: AuthProvider<Gated> = {
  client: getClient,
  async gate(session, _fresh, report) {
    report({ status: "signed-in", session });
  },
};

export const session = createSession(happyview, ROOT || "/", ROOT);

/** The admin API, called as the signed-in account. */
export function sessionSend(current: HappyViewSession): (request: AdminRequest) => Promise<Response> {
  return async ({ method, path, query, json, body, cache }) => {
    const search = query?.toString();
    try {
      return await current.fetchHandler(`${path}${search ? `?${search}` : ""}`, {
        method,
        cache,
        ...(body
          ? { headers: { "content-type": body.contentType }, body: body.bytes as BodyInit }
          : json === undefined
            ? {}
            : { headers: { "content-type": "application/json" }, body: JSON.stringify(json) }),
      });
    } catch (cause) {
      throw new AdminApiError("network", cause instanceof Error ? cause.message : "Couldn't reach the instance.");
    }
  };
}
