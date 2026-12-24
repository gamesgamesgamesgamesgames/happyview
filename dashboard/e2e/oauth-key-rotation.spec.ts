import { test, expect, type APIRequestContext, type Page } from "./fixtures";
import {
  createFakeOauthSessionPinnedToKid,
  getOauthSessionSigningKid,
  getOauthSessionTokenState,
  markPdsEmailVerified,
  resetServiceIdentity,
  setServiceIdentityMode,
  waitForRealAccessTokenExpiry,
} from "./auth-helper";
import { attachThroughSetup, signInAgain, skipIdentity } from "./flows";
import { fact, toastWith } from "./screen";
import { createPdsAccount, type Account } from "./session";

type Key = { kid: string; status: string; session_count: number; activates_at: string | null };

/** An account whose email is verified, so its PDS will send it a PLC code. */
async function verifiedAccount(): Promise<Account> {
  const account = await createPdsAccount("keyrotation");
  await markPdsEmailVerified(account.did);
  return account;
}

async function listKeys(api: APIRequestContext): Promise<Key[]> {
  const resp = await api.get("/admin/oauth/instance-key");
  expect(resp.ok(), `list: ${await resp.text()}`).toBeTruthy();
  return ((await resp.json()) as { keys: Key[] }).keys;
}

const short = (kid: string) => kid.slice(0, 8);
const plural = (count: number, word: string) => `${count} ${count === 1 ? word : `${word}s`}`;

const keyRow = (page: Page, kid: string) => page.getByRole("list", { name: "OAuth signing keys" }).getByRole("listitem").filter({ has: page.getByRole("heading", { name: kid }) });

async function openKeys(page: Page) {
  await page.goto("/dashboard/service-identity/oauth-keys");
  await expect(page.getByRole("list", { name: "OAuth signing keys" })).toBeVisible();
}

async function rotate(page: Page, immediately: boolean) {
  await page.getByRole("button", { name: "Rotate key" }).click();
  const dialog = page.getByRole("dialog", { name: /^(Rotate the signing key|Switch to pending key .+)\?$/ });
  await expect(dialog).toBeVisible();
  if (immediately) await dialog.getByLabel("Switch now, for a leaked key").check();
  await dialog.getByRole("button", { name: immediately ? "Switch now" : "Rotate key" }).click();
}

test.describe("OAuth instance key rotation, live proof against a real PDS", () => {
  // The tests share the rotation and the accounts the first one sets up, so
  // they run as one chain: a failure skips the rest, and a retry reruns the
  // chain from the start rather than a later test alone in a fresh worker,
  // where it would find nothing set up.
  test.describe.configure({ mode: "serial", timeout: 180_000 });

  let accountA: Account;
  let accountB: Account;
  let kidBeforeRotation: string;
  let kidAfterRotation: string;

  test.afterAll(async ({ api }) => {
    await resetServiceIdentity();
    await skipIdentity(api);
  });

  test("a session pinned to the retiring key survives a forced refresh after rotation", async ({ page, api }) => {
    test.setTimeout(900_000);

    accountA = await verifiedAccount();
    await resetServiceIdentity();
    await attachThroughSetup(page, accountA);
    await setServiceIdentityMode("attach_account", { did: accountA.did, attachedAccountDid: accountA.did });

    const pinned = await getOauthSessionSigningKid(accountA.did);
    expect(pinned, "the real OAuth callback must have pinned signing_kid on the session it created").toBeTruthy();
    kidBeforeRotation = pinned!;

    const rotateResp = await api.post("/admin/oauth/instance-key/rotate", { data: { immediate: true } });
    expect(rotateResp.ok(), `rotate: ${await rotateResp.text()}`).toBeTruthy();
    const rotated = (await rotateResp.json()) as { kid: string; orphaned_sessions: number };
    kidAfterRotation = rotated.kid;
    expect(kidAfterRotation).not.toBe(kidBeforeRotation);

    const { accessToken: accessTokenBefore } = await getOauthSessionTokenState(accountA.did);
    await waitForRealAccessTokenExpiry(accountA.did);

    const triggerResp = await api.post("/admin/service-entries/sync-plc/request", { data: {} });
    const triggerBody = await triggerResp.text();
    expect(triggerResp.status(), `expected the PDS to accept the signature request through the refreshed session, got: ${triggerResp.status()} ${triggerBody}`).toBe(204);

    const after = await getOauthSessionTokenState(accountA.did);
    expect(after.accessToken).not.toBe(accessTokenBefore);
    expect(after.expiresAt && new Date(after.expiresAt).getTime() > Date.now(), `expected a future expiry after refresh, got ${after.expiresAt}`).toBeTruthy();
    expect(await getOauthSessionSigningKid(accountA.did), "signing_kid must stay pinned to the key that established the session").toBe(kidBeforeRotation);
  });

  test("a freshly established session after rotation pins to the new current key", async ({ page }) => {
    accountB = await verifiedAccount();
    await resetServiceIdentity();
    await attachThroughSetup(page, accountB);

    const pinnedB = await getOauthSessionSigningKid(accountB.did);
    expect(pinnedB, "a session established after rotation must pin to the new current key, not the retired one").toBe(kidAfterRotation);
    expect(pinnedB).not.toBe(kidBeforeRotation);
  });

  test("the same account logging in again after rotation moves the pin to the new key", async ({ page }) => {
    // Its session from the first test is still stored, so setup wouldn't ask
    // again: the second login is Service Identity's "Sign in again".
    await setServiceIdentityMode("attach_account", { did: accountA.did, attachedAccountDid: accountA.did });
    await signInAgain(page, accountA);

    const pinnedAgain = await getOauthSessionSigningKid(accountA.did);
    expect(
      pinnedAgain,
      "a second real login for the same account must move the pin to the key current at the time of THIS exchange, not keep the stale pin from before rotation",
    ).toBe(kidAfterRotation);
    expect(pinnedAgain).not.toBe(kidBeforeRotation);
  });
});

test.describe("OAuth signing keys, list and revoke", () => {
  test.beforeEach(async () => {
    await setServiceIdentityMode("not_exposed");
  });

  test.afterAll(async ({ api }) => {
    await resetServiceIdentity();
    await skipIdentity(api);
  });

  test("switching now moves the current key to retiring, and revoking it ends its sessions", async ({ page, api }) => {
    const current = (await listKeys(api)).find((k) => k.status === "current");
    expect(current, "expected an existing current instance key").toBeTruthy();
    const { kid, session_count: sessions } = current!;

    await openKeys(page);
    const row = keyRow(page, kid);
    await expect(row.getByText("current", { exact: true })).toBeVisible();
    await expect(row.getByRole("button", { name: `Revoke key ${short(kid)}` })).toHaveCount(0);

    await rotate(page, true);
    await expect(toastWith(page, new RegExp(`is signing now\\. Key ${short(kid)} is still published and keeps its sessions: revoke it to end them\\.`))).toBeVisible();
    await expect(row.getByText("retiring", { exact: true })).toBeVisible();
    await expect(fact(row, "sessions")).toHaveText(String(sessions));

    await row.getByRole("button", { name: `Revoke key ${short(kid)}` }).click();
    const dialog = page.getByRole("dialog", { name: `Revoke key ${short(kid)}?` });
    await expect(dialog).toContainText(
      sessions > 0 ? `It's unpublished now. The ${plural(sessions, "session")} it signed end, and those people have to sign in again.` : "It's unpublished now. No sessions use it.",
    );
    await dialog.getByRole("button", { name: "Revoke key" }).click();
    await expect(toastWith(page, `Ended ${plural(sessions, "session")}.`)).toBeVisible();

    await expect(row.getByText("revoked", { exact: true })).toBeVisible();
    await expect(row.getByRole("button", { name: `Revoke key ${short(kid)}` })).toHaveCount(0);
    expect((await listKeys(api)).find((k) => k.kid === kid)?.status).toBe("revoked");
  });

  test("revoking a retiring key with live sessions says how many end, and ends them", async ({ page, api }) => {
    const rotate1 = await api.post("/admin/oauth/instance-key/rotate", { data: { immediate: true } });
    expect(rotate1.ok(), `rotate: ${await rotate1.text()}`).toBeTruthy();
    const { kid: targetKid } = (await rotate1.json()) as { kid: string };

    const suffix = Date.now().toString(36) + Math.random().toString(36).slice(2, 6);
    for (const did of [`did:plc:e2e-fake-session-${suffix}-a`, `did:plc:e2e-fake-session-${suffix}-b`]) {
      await createFakeOauthSessionPinnedToKid(did, targetKid);
      expect(await getOauthSessionSigningKid(did), `expected ${did}'s session to be pinned to ${targetKid}`).toBe(targetKid);
    }

    const rotate2 = await api.post("/admin/oauth/instance-key/rotate", { data: { immediate: true } });
    expect(rotate2.ok(), `rotate: ${await rotate2.text()}`).toBeTruthy();

    const target = (await listKeys(api)).find((k) => k.kid === targetKid);
    expect(target, "expected the key sessions were established against to still be listed").toBeTruthy();
    expect(target!.status).toBe("retiring");
    expect(target!.session_count, "expected exactly the 2 sessions planted above, before touching the UI: a mismatch here is a backend count bug, not a UI one").toBe(2);

    await openKeys(page);
    const row = keyRow(page, targetKid);
    await expect(row.getByText("retiring", { exact: true })).toBeVisible();
    await expect(fact(row, "sessions")).toHaveText("2");

    await row.getByRole("button", { name: `Revoke key ${short(targetKid)}` }).click();
    const dialog = page.getByRole("dialog", { name: `Revoke key ${short(targetKid)}?` });
    await expect(dialog).toContainText("It's unpublished now. The 2 sessions it signed end, and those people have to sign in again.");
    await dialog.getByRole("button", { name: "Revoke key" }).click();
    await expect(toastWith(page, "Ended 2 sessions.")).toBeVisible();

    await expect(row.getByText("revoked", { exact: true })).toBeVisible();
    await expect(fact(row, "sessions ended")).toHaveText("2");

    const revoked = (await listKeys(api)).find((k) => k.kid === targetKid);
    expect(revoked?.status).toBe("revoked");
    expect(
      revoked?.session_count,
      "session_counts_by_kid does not filter on key status, so this must still read 2 after revoke: it counts rows still pinned to this now-dead kid, not currently usable sessions",
    ).toBe(2);
  });

  test("rotating publishes a pending key while the current key keeps signing", async ({ page, api }) => {
    const currentBefore = (await listKeys(api)).find((k) => k.status === "current");
    expect(currentBefore, "expected a current instance key").toBeTruthy();

    await openKeys(page);
    await rotate(page, false);
    await expect(toastWith(page, /^Key \S+ takes over at /)).toBeVisible();

    const after = await listKeys(api);
    const pending = after.find((k) => k.status === "pending");
    expect(pending, "the new key waits as pending").toBeTruthy();
    expect(pending!.activates_at).toBeTruthy();
    expect(after.find((k) => k.status === "current")?.kid).toBe(currentBefore!.kid);

    const row = keyRow(page, pending!.kid);
    await expect(row.getByText("pending", { exact: true })).toBeVisible();
    await expect(fact(row, "takes over").locator("time").first()).toBeVisible();
  });
});
