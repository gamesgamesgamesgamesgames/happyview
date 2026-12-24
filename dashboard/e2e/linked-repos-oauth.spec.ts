import { test, expect } from "./fixtures";
import { awaitConsentOrCallback, submitPdsLogin } from "./auth-helper";
import { BASE_URL, createPdsAccount, PDS_PASSWORD, type Account } from "./session";

const TEST_NSID = "test.e2e.linkedoauth.note";
const TEST_LEXICON = {
  lexicon: 1,
  id: TEST_NSID,
  defs: {
    main: {
      type: "record",
      key: "tid",
      record: { type: "object", properties: { text: { type: "string" } } },
    },
  },
};

/**
 * The one path nothing else covers: an invite link followed all the way through
 * a REAL PDS authorization. Every other test either calls `flow::complete`
 * directly or asserts an expected failure, which is exactly how a missing
 * `atproto` scope in the authorization request survived twelve reviews: the
 * first thing a real user does had never been exercised.
 */
test.describe("Linked repos, real OAuth authorization", () => {
  test.describe.configure({ mode: "serial", timeout: 180_000 });

  let account: Account;
  let grantId: string;
  let inviteToken: string;

  test.beforeAll(async ({ api }) => {
    account = await createPdsAccount("linkedrepo");
    const lex = await api.post("/admin/lexicons", { data: { lexicon_json: TEST_LEXICON, backfill: false } });
    if (!lex.ok() && !(await lex.text()).includes("already exists")) throw new Error(`lexicon seed failed: ${lex.status()}`);

    const created = await api.post("/admin/linked-repos", { data: { reason: "e2e real-oauth grant", scopes: `repo:${TEST_NSID}?action=create` } });
    expect(created.ok(), `create grant: ${await created.text()}`).toBeTruthy();
    grantId = (await created.json()).id;

    const invited = await api.post(`/admin/linked-repos/${grantId}/invite`, { data: {} });
    expect(invited.ok()).toBeTruthy();
    inviteToken = (await invited.json()).invite_url.split("token=")[1];
  });

  test.afterAll(async ({ api }) => {
    if (grantId) await api.delete(`/admin/linked-repos/${grantId}`);
  });

  test("an invite link authorizes a real repo end to end", async ({ browser }) => {
    // A stranger following a link: nobody is signed in to the dashboard.
    const context = await browser.newContext({ baseURL: BASE_URL, ignoreHTTPSErrors: true });
    const page = await context.newPage();
    await page.goto(`/auth/linked-repo/start?token=${inviteToken}`);
    await expect(page).toHaveURL(/\/link\/start\/?\?token=/);
    // The landing page says what is being asked before asking for anything.
    await expect(page.getByText(TEST_NSID).first()).toBeVisible({ timeout: 15000 });

    // The DID, not the handle: `.test` domains cannot be resolved from inside
    // the Docker network, and `resolve_identifier` accepts either.
    await page.getByPlaceholder("you.bsky.social").fill(account.did);
    await page.getByRole("button", { name: "Continue" }).click();

    await page.waitForURL(/pds\.localhost/, { timeout: 60000 });
    await submitPdsLogin(page, account.handle, PDS_PASSWORD);
    const outcome = await awaitConsentOrCallback(page);
    expect(outcome === "consent" || outcome === "callback", `expected the PDS consent screen or a redirect back, got ${outcome} at ${page.url()}`).toBeTruthy();
    if (outcome === "consent") await page.getByRole("button", { name: /^authorize$/i }).click();

    // The invitee lands on the public result page, never the admin dashboard.
    await page.waitForURL(/\/link\/result/, { timeout: 60000 });
    expect(new URL(page.url()).searchParams.get("status"), `expected success, got ${page.url()}`).toBe("success");
    // This grant was created open (no handle), so the result names the DID it bound.
    await expect(page.getByText(account.did).first()).toBeVisible();
    await context.close();
  });

  test("the grant is now active and bound to the authorized DID", async ({ api }) => {
    const { linked_repos } = await (await api.get("/admin/linked-repos")).json();
    const grant = linked_repos.find((g: { id: string }) => g.id === grantId);
    expect(grant, "the grant should still exist").toBeTruthy();
    expect(grant.status).toBe("active");
    expect(grant.did).toBe(account.did);
    expect(grant.last_error).toBeNull();
  });

  test("linking retires the invite", async ({ api }) => {
    const resp = await api.get(`/admin/linked-repos/${grantId}/invites`);
    expect(resp.ok()).toBeTruthy();
    const { invites } = await resp.json();
    expect(invites, "a completed link must leave no outstanding invites").toHaveLength(0);
  });
});
