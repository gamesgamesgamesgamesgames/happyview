import { request, type APIRequestContext, type Browser, type BrowserContext, type Page } from "@playwright/test";
import pg from "pg";
import { awaitConsentOrCallback, DB_URL, sessionCookie, submitPdsLogin } from "./auth-helper";

export const BASE_URL = process.env.PLAYWRIGHT_BASE_URL || "https://happyview.127-0-0-1.sslip.io";
const PDS_URL = "http://localhost:3100";
const PLC_URL = "http://localhost:2582";
export const PDS_PASSWORD = "Test-password-e2e-123";

export type Account = { did: string; handle: string; password: string };

/** A fresh account on the stack's PDS. */
export async function createPdsAccount(prefix: string): Promise<Account> {
  const suffix = `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`;
  const handle = `${prefix}-${suffix}.test`;
  const resp = await fetch(`${PDS_URL}/xrpc/com.atproto.server.createAccount`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ email: `${prefix}-${suffix}@example.com`, handle, password: PDS_PASSWORD }),
  });
  if (!resp.ok) throw new Error(`PDS createAccount failed (${resp.status}): ${await resp.text()}`);
  const data = (await resp.json()) as { did: string; handle?: string };
  return { did: data.did, handle: data.handle ?? handle, password: PDS_PASSWORD };
}

/** Makes `did` a user of the instance: a super user, or one holding exactly `permissions`. */
export async function makeUser(did: string, permissions: string[] | "super" = "super"): Promise<void> {
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    const id = `e2e-user-${did}`;
    const now = new Date().toISOString();
    await client.query(
      `INSERT INTO happyview_users (id, did, is_super, created_at) VALUES ($1, $2, $3, $4)
       ON CONFLICT (did) DO UPDATE SET is_super = $3`,
      [id, did, permissions === "super" ? 1 : 0, now],
    );
    const { rows } = await client.query<{ id: string }>("SELECT id FROM happyview_users WHERE did = $1", [did]);
    const userId = rows[0]!.id;
    await client.query("DELETE FROM happyview_user_permissions WHERE user_id = $1", [userId]);
    if (permissions !== "super") {
      for (const permission of permissions) {
        await client.query(`INSERT INTO happyview_user_permissions (user_id, permission, granted_by, granted_at) VALUES ($1, $2, NULL, $3)`, [userId, permission, now]);
      }
    }
  } finally {
    await client.end();
  }
}

const doh = (name: string, did: string | null) =>
  JSON.stringify({ Status: did ? 0 : 3, Answer: did ? [{ name, type: 16, TTL: 60, data: `"did=${did}"` }] : [] });

async function resolveOnPds(handle: string): Promise<string | null> {
  const resp = await fetch(`${PDS_URL}/xrpc/com.atproto.identity.resolveHandle?handle=${encodeURIComponent(handle)}`);
  if (!resp.ok) return null;
  return ((await resp.json()) as { did?: string }).did ?? null;
}

/**
 * The dashboard resolves handles and DIDs in the browser, through public
 * DNS-over-HTTPS and plc.directory. The stack's accounts live on its own PLC
 * and PDS, so those lookups are answered from there, and the public handle
 * typeahead suggests nothing.
 */
export async function routeIdentity(context: BrowserContext): Promise<void> {
  await context.route("https://dns.google/resolve**", async (route) => {
    const name = new URL(route.request().url()).searchParams.get("name") ?? "";
    const handle = name.replace(/^_atproto\./, "").replace(/\.$/, "");
    await route.fulfill({ contentType: "application/dns-json", body: doh(name, await resolveOnPds(handle)) });
  });
  await context.route(/^https:\/\/[^/]+\.test\/\.well-known\/atproto-did$/, async (route) => {
    const did = await resolveOnPds(new URL(route.request().url()).hostname);
    await route.fulfill(did ? { contentType: "text/plain", body: did } : { status: 404, body: "" });
  });
  await context.route("https://typeahead.waow.tech/**", (route) => route.fulfill({ json: { actors: [] } }));
  await context.route("https://plc.directory/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    const resp = await fetch(`${PLC_URL}${pathname}`);
    await route.fulfill({ status: resp.status, contentType: resp.headers.get("content-type") ?? "application/json", body: Buffer.from(await resp.arrayBuffer()) });
  });
}

/**
 * The stack's PDS can't expand `include:dev.happyview.adminFull`: it resolves
 * permission sets only from public hosts, and the set's authority isn't one
 * here. So every sign-in it grants is refused at /admin. The dashboard's admin
 * requests go to the server as the same account's cookie session instead,
 * which needs no grant. The grant check itself is covered by the server's own
 * tests.
 */
export async function adminAsCookie(context: BrowserContext, did: string): Promise<void> {
  const cookie = sessionCookie(did);
  await context.route(`${BASE_URL}/admin/**`, async (route) => {
    const { authorization: _a, dpop: _d, "x-client-key": _k, ...headers } = route.request().headers();
    // The browser adds fetch metadata after the route sees the request; a request from the dashboard's own pages is same-origin.
    const site = new URL(route.request().frame().url()).origin === new URL(BASE_URL).origin ? { "sec-fetch-site": "same-origin" } : {};
    await route.fulfill({ response: await route.fetch({ headers: { ...headers, ...site, cookie } }) });
  });
}

/** Signs `account` in through the dashboard's own form and the PDS, and waits for the dashboard to show itself. */
export async function signIn(page: Page, account: Account, path = "/dashboard/"): Promise<void> {
  await page.goto(path);
  const handle = page.locator("#hv-handle");
  await handle.waitFor({ timeout: 30_000 });
  await handle.fill(account.handle);
  await page.locator("[data-sign-in] button[type=submit]").click();
  await page.locator("#username").waitFor({ timeout: 30_000 });
  await submitPdsLogin(page, account.handle, account.password);
  if ((await awaitConsentOrCallback(page)) === "consent") await page.getByRole("button", { name: /^authorize$/i }).click();
  await page.waitForURL((url) => url.href.startsWith(BASE_URL), { timeout: 60_000 });
  await page.waitForFunction(() => document.documentElement.dataset.session === "signed-in" || location.pathname.endsWith("/setup"), null, { timeout: 60_000 });
}

/** A browser context signed in as `account`, with the stack's identity lookups answered. */
export async function signedInContext(browser: Browser, account: Account, path?: string): Promise<BrowserContext> {
  const context = await browser.newContext({ baseURL: BASE_URL, ignoreHTTPSErrors: true });
  await routeIdentity(context);
  await adminAsCookie(context, account.did);
  const page = await context.newPage();
  await signIn(page, account, path);
  await page.close();
  return context;
}

/** The admin API as `did`, outside the browser, for a spec's setup and checks. Its cookie never reaches the dashboard. */
export async function adminApi(did: string, headers: Record<string, string> = {}): Promise<APIRequestContext> {
  return request.newContext({
    baseURL: BASE_URL,
    ignoreHTTPSErrors: true,
    extraHTTPHeaders: { cookie: sessionCookie(did), origin: new URL(BASE_URL).origin, ...headers },
  });
}
