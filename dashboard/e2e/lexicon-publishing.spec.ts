import pg from "pg";
import { test, expect, type APIRequestContext, type Page } from "./fixtures";
import { removeTestUser, restoreServiceIdentity, setServiceIdentityMode, snapshotServiceIdentity, DB_URL } from "./auth-helper";
import { adminApi, createPdsAccount, makeUser, signedInContext } from "./session";
import { fact, lexiconCards } from "./screen";

/**
 * The publishing dashboard against the real API, with no account that can
 * actually receive a record: the instance is did:web, or attached to a DID
 * whose session is a stand-in no PDS would accept, and the only linked repo
 * is a grant nobody has authorized. A real publish is covered by
 * lexicon-publishing-oauth.spec.ts.
 */

const ALPHA = "test.e2e.pub.alpha";
const BETA = "test.e2e.pub.beta";
const GAMMA = "test.e2e.pub.gamma";
const OTHER = "test.e2e.pubother.thing";
const SEEDED = [ALPHA, BETA, GAMMA, OTHER];

const PREFIX = "test.e2e.pub.*";
const ATTACHED_DID = "did:plc:e2epublishinginstance";
const STANDBY_DID = "did:plc:e2epublishingstandby";
const DID_WEB_REASON = "the instance identity is did:web and has no repo";
const PENDING_REASON = "this linked repo has not been authorized yet";
const NO_SESSION_REASON =
  "the attached account needs to sign in again from Service Identity";
const SCHEMA_SCOPE =
  "atproto repo:com.atproto.lexicon.schema?action=create&action=update&action=delete";

/**
 * A session row for the attached account carrying the schema scope, which is
 * all the instance target reads; its token reaches no PDS, and nothing here
 * publishes.
 */
async function seedAttachedSession(): Promise<void> {
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    const now = new Date().toISOString();
    const sessionData = JSON.stringify({
      token_set: {
        access_token: "e2e-lexicon-publishing-unusable",
        scope: SCHEMA_SCOPE,
        expires_at: new Date(Date.now() + 3600_000).toISOString(),
      },
    });
    await client.query(
      `INSERT INTO happyview_oauth_sessions (did, session_data, created_at, updated_at)
       VALUES ($1, $2, $3, $3)
       ON CONFLICT (did) DO UPDATE SET session_data = $2, updated_at = $3`,
      [ATTACHED_DID, sessionData, now],
    );
  } finally {
    await client.end();
  }
}

async function removeAttachedSession(): Promise<void> {
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    await client.query("DELETE FROM happyview_oauth_sessions WHERE did = $1", [
      ATTACHED_DID,
    ]);
  } finally {
    await client.end();
  }
}

/**
 * A second destination that stays able to publish, bound and given a granted
 * session by hand, so the page stays open while the instance is taken away.
 * Nothing here publishes, so its token reaches no PDS either.
 */
async function activateStandbyRepo(grantId: string): Promise<void> {
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    const now = new Date().toISOString();
    await client.query(
      `UPDATE happyview_linked_repos
       SET did = $1, status = 'active', authorized_at = $2, last_refreshed_at = $2
       WHERE id = $3`,
      [STANDBY_DID, now, grantId],
    );
    const sessionData = JSON.stringify({
      dpop_key: {},
      token_set: {
        sub: STANDBY_DID,
        scope: SCHEMA_SCOPE,
        access_token: "e2e-lexicon-publishing-unusable",
        token_type: "DPoP",
      },
    });
    await client.query(
      `INSERT INTO happyview_linked_repo_sessions (did, session_data, updated_at)
       VALUES ($1, $2, $3)
       ON CONFLICT (did) DO UPDATE SET session_data = $2, updated_at = $3`,
      [STANDBY_DID, sessionData, now],
    );
  } finally {
    await client.end();
  }
}

async function removeStandbySession(): Promise<void> {
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    await client.query(
      "DELETE FROM happyview_linked_repo_sessions WHERE did = $1",
      [STANDBY_DID],
    );
  } finally {
    await client.end();
  }
}

const PAGE = "/dashboard/publishing";

function lexicon(id: string) {
  return {
    lexicon: 1,
    id,
    defs: {
      main: {
        type: "record",
        key: "tid",
        record: { type: "object", properties: { text: { type: "string" } } },
      },
    },
  };
}

type Rule = { id: string; pattern: string };

async function rules(request: APIRequestContext): Promise<Rule[]> {
  const resp = await request.get("/admin/lexicon-publishing");
  expect(resp.ok()).toBeTruthy();
  return (await resp.json()).rules;
}

async function createRule(request: APIRequestContext, body: Record<string, unknown>) {
  return request.post("/admin/lexicon-publishing/rules", { data: body });
}

const ruleList = (page: Page) => page.getByRole("list", { name: "Publishing rules" });
const ruleRows = (page: Page) => ruleList(page).getByRole("listitem");
const ruleRow = (page: Page, pattern: string) => ruleRows(page).filter({ has: page.getByRole("heading", { name: pattern, exact: true }) });
const setupSection = (page: Page) => page.getByRole("region", { name: /^(Set up an account to publish to|No account can be published to)$/ });
const cards = (page: Page) => lexiconCards(page, "test.e2e.pub", ALPHA);

/** A lexicon's own page, at its Publishing tab. */
async function publishingTab(page: Page, nsid: string) {
  await page.goto(`/dashboard/lexicons/${nsid}/publishing`);
  const section = page.getByRole("region", { name: "publishing" });
  await expect(section).toBeVisible();
  return section;
}

/** The "Destination" setting on a lexicon's Publishing tab. */
const destination = (section: ReturnType<Page["getByRole"]>) => section.locator(".hv-setting").filter({ hasText: /^Destination/ });

async function openAddRule(page: Page) {
  await page.getByRole("button", { name: "Add rule" }).click();
  const dialog = page.getByRole("dialog", { name: "Add a publishing rule" });
  await expect(dialog).toBeVisible();
  return dialog;
}

test.describe("Lexicon publishing dashboard", () => {
  test.describe.configure({ mode: "serial" });

  let identity: Awaited<ReturnType<typeof snapshotServiceIdentity>>;
  let grantId: string;
  let standbyId: string;
  let readerDid: string | undefined;

  test.beforeAll(async ({ api }) => {
    identity = await snapshotServiceIdentity();
    await setServiceIdentityMode("did_web", { did: "did:web:localhost" });
    for (const id of SEEDED) {
      const resp = await api.post("/admin/lexicons", { data: { lexicon_json: lexicon(id), backfill: false } });
      expect(resp.ok(), `seed ${id}: ${await resp.text()}`).toBeTruthy();
    }
    const grant = await api.post("/admin/linked-repos", { data: { reason: "e2e lexicon publishing", scopes: SCHEMA_SCOPE } });
    expect(grant.ok(), `create grant: ${await grant.text()}`).toBeTruthy();
    grantId = (await grant.json()).id;
    const standby = await api.post("/admin/linked-repos", { data: { reason: "e2e lexicon publishing standby", scopes: SCHEMA_SCOPE } });
    expect(standby.ok(), `create standby: ${await standby.text()}`).toBeTruthy();
    standbyId = (await standby.json()).id;
  });

  test.afterAll(async ({ api }) => {
    // Later projects depend on the identity, so it goes back before any
    // other cleanup can fail and skip it. Undefined means the snapshot was
    // never taken, and restoring that would delete the identity outright.
    try {
      if (identity !== undefined) await restoreServiceIdentity(identity);
    } finally {
      await removeAttachedSession();
      await removeStandbySession();
      for (const rule of await rules(api)) {
        if (rule.pattern === "*" || rule.pattern.startsWith("test.e2e.pub")) await api.delete(`/admin/lexicon-publishing/rules/${rule.id}`);
      }
      for (const id of SEEDED) await api.delete(`/admin/lexicons/${id}`);
      if (grantId) await api.delete(`/admin/linked-repos/${grantId}`);
      if (standbyId) await api.delete(`/admin/linked-repos/${standbyId}`);
      if (readerDid) await removeTestUser(readerDid);
    }
  });

  test("with nowhere to publish, the page says what to set up and the API refuses", async ({ page, api }) => {
    await page.goto(PAGE);
    const setup = setupSection(page);
    await expect(setup.getByRole("heading", { name: "Set up an account to publish to" })).toBeVisible();
    await expect(setup).toContainText(DID_WEB_REASON);
    await expect(setup.getByRole("link", { name: "Open Service Identity →" })).toHaveAttribute("href", /\/dashboard\/service-identity\/?$/);
    await expect(setup).toContainText(PENDING_REASON);
    await expect(setup.getByRole("link", { name: "Link a repo →" })).toHaveAttribute("href", /\/dashboard\/linked-repos\/?$/);
    await expect(page.getByRole("button", { name: "Add rule" })).toBeHidden();

    // The lexicon's own tab still says where its record would be looked up.
    const tab = await publishingTab(page, ALPHA);
    await expect(destination(tab)).toContainText("None");
    await expect(tab).toContainText("No publishing rule matches this lexicon");
    await expect(tab).toContainText("_lexicon.pub.e2e.test · not set");

    const instance = await createRule(api, { pattern: PREFIX, target_kind: "instance" });
    expect(instance.status()).toBe(400);
    expect((await instance.json()).error).toBe(DID_WEB_REASON);
    const pending = await createRule(api, { pattern: PREFIX, target_kind: "linked_repo", linked_repo_id: grantId });
    expect(pending.status()).toBe(400);
    expect((await pending.json()).error).toBe(PENDING_REASON);
    expect(await rules(api)).toEqual([]);
  });

  test("an attached account without a session cannot receive lexicons", async ({ page, api }) => {
    await setServiceIdentityMode("attach_account", { attachedAccountDid: ATTACHED_DID });
    await removeAttachedSession();

    const overview = await (await api.get("/admin/lexicon-publishing")).json();
    const target = overview.targets.find((t: { kind: string }) => t.kind === "instance");
    expect(target.available).toBe(false);
    expect(target.unavailable_reason).toBe(NO_SESSION_REASON);

    await page.goto(PAGE);
    await expect(setupSection(page)).toContainText(NO_SESSION_REASON);
    await expect(setupSection(page).getByRole("link", { name: "Open Service Identity →" })).toBeVisible();

    const refused = await createRule(api, { pattern: PREFIX, target_kind: "instance" });
    expect(refused.status()).toBe(400);
    expect((await refused.json()).error).toBe(NO_SESSION_REASON);
    expect(await rules(api)).toEqual([]);
  });

  test("once an account can receive lexicons, rules can be added", async ({ page, api }) => {
    await seedAttachedSession();
    expect(await rules(api)).toEqual([]);
    await page.goto(PAGE);
    await expect(page.getByRole("heading", { name: "No publishing rules yet" })).toBeVisible();
    await expect(setupSection(page)).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Add rule" })).toBeVisible();

    const card = await cards(page);
    for (const nsid of SEEDED) await expect(fact(card(nsid), "last publish")).toHaveText("No rule");
  });

  test("the add dialog offers an unauthorized linked repo only as disabled", async ({ page }) => {
    await seedAttachedSession();
    await page.goto(PAGE);
    const dialog = await openAddRule(page);
    const targets = dialog.getByRole("group", { name: "Publishes to" });
    const instance = targets.getByRole("radio", { name: ATTACHED_DID });
    await expect(instance).toBeEnabled();
    await expect(instance).toBeChecked();
    const repos = targets.getByRole("radio", { name: new RegExp(`^A linked repo \\(${PENDING_REASON}\\)$`) });
    await expect(repos).toHaveCount(2);
    for (const repo of await repos.all()) await expect(repo).toBeDisabled();

    await dialog.getByLabel("Pattern").fill(PREFIX);
    await expect(dialog.locator("#rule-pattern-helper")).toHaveText("Matches 3 lexicons. It can't be changed later.");
    // Nothing here can actually write, so a reconcile must have nothing to do.
    const auto = dialog.getByRole("switch", { name: "Publish automatically" });
    await expect(auto).toBeChecked();
    await auto.click();
    await expect(auto).not.toBeChecked();
    await dialog.getByRole("button", { name: "Add rule" }).click();
    await expect(dialog).toBeHidden();

    await expect(ruleRows(page)).toHaveCount(1);
    const row = ruleRow(page, PREFIX);
    await expect(fact(row, "publishes to")).toContainText(ATTACHED_DID);
    await expect(fact(row, "lexicons")).toHaveText("3");
    await expect(row.getByRole("switch", { name: /^Publish automatically ?: test\.e2e\.pub\.\*$/ })).not.toBeChecked();
    await expect(page.getByText("Lexicons no rule matches aren't published.")).toBeVisible();

    const card = await cards(page);
    for (const nsid of [ALPHA, BETA, GAMMA]) await expect(fact(card(nsid), "last publish")).toHaveText("Not published");
    await expect(fact(card(OTHER), "last publish")).toHaveText("No rule");

    // Losing the session strands the rule rather than removing it, and the
    // edit dialog says why the instance can't be chosen. The standby repo
    // keeps the page open meanwhile.
    await activateStandbyRepo(standbyId);
    await removeAttachedSession();
    await page.goto(PAGE);
    await expect(fact(ruleRow(page, PREFIX), "publishes to")).toContainText(NO_SESSION_REASON);
    await ruleRow(page, PREFIX).getByRole("button", { name: `Change where ${PREFIX} publishes` }).click();
    const edit = page.getByRole("dialog", { name: `Edit the rule for ${PREFIX}` });
    const stranded = edit.getByRole("radio", { name: `This instance's account (${NO_SESSION_REASON})` });
    await expect(stranded).toBeDisabled();
    await expect(edit.getByRole("radio", { name: STANDBY_DID })).toBeEnabled();
    await edit.getByRole("button", { name: "Cancel" }).click();
    await seedAttachedSession();
  });

  test("rules are created, refused and ordered through the API", async ({ page, api }) => {
    const prefix = (await rules(api)).find((r) => r.pattern === PREFIX);
    expect(prefix, "the dialog's rule should exist").toBeTruthy();

    const catchAll = await createRule(api, { pattern: "*", target_kind: "instance", auto_publish: false });
    expect(catchAll.status(), await catchAll.text()).toBe(201);
    const catchAllId = (await catchAll.json()).id;

    const exact = await createRule(api, { pattern: ` ${ALPHA} `, target_kind: "instance" });
    expect(exact.status(), await exact.text()).toBe(201);
    const exactRule = await exact.json();
    expect(exactRule.pattern).toBe(ALPHA);
    expect(exactRule.auto_publish).toBe(false);
    expect(exactRule.target.available).toBe(true);
    expect(exactRule.target.did).toBe(ATTACHED_DID);

    const duplicate = await createRule(api, { pattern: "TEST.E2E.PUB.*", target_kind: "instance" });
    expect(duplicate.status()).toBe(409);
    expect((await duplicate.json()).error).toBe(`a rule for ${PREFIX} already exists`);

    for (const bad of ["com.*.foo", "**", "com", ""]) {
      const resp = await createRule(api, { pattern: bad, target_kind: "instance" });
      expect(resp.status(), `pattern ${JSON.stringify(bad)}`).toBe(400);
    }

    const toPending = await api.patch(`/admin/lexicon-publishing/rules/${exactRule.id}`, { data: { target_kind: "linked_repo", linked_repo_id: grantId } });
    expect(toPending.status()).toBe(400);
    expect((await toPending.json()).error).toBe(PENDING_REASON);
    const unchanged = await api.patch(`/admin/lexicon-publishing/rules/${exactRule.id}`, { data: { auto_publish: false } });
    expect(unchanged.status()).toBe(200);
    expect((await unchanged.json()).target_kind).toBe("instance");

    // Most specific first: exact, then prefix, then the catch-all.
    expect((await rules(api)).map((r) => r.pattern)).toEqual([ALPHA, PREFIX, "*"]);

    await page.goto(PAGE);
    await expect(ruleRows(page).getByRole("heading")).toHaveText([ALPHA, PREFIX, "*"]);
    // A catch-all leaves nothing unmatched.
    await expect(page.getByText("Lexicons no rule matches aren't published.")).toHaveCount(0);
    for (const [nsid, pattern] of [
      [ALPHA, ALPHA],
      [BETA, PREFIX],
      [OTHER, "*"],
    ] as const) {
      await expect(destination(await publishingTab(page, nsid))).toContainText(`Handled by the ${pattern} rule`);
    }

    const removed = await api.delete(`/admin/lexicon-publishing/rules/${catchAllId}`);
    expect(removed.status()).toBe(204);
    const again = await api.delete(`/admin/lexicon-publishing/rules/${catchAllId}`);
    expect(again.status()).toBe(404);
    expect((await rules(api)).map((r) => r.pattern)).toEqual([ALPHA, PREFIX]);
  });

  test("the add dialog reads a pattern and counts what it would cover", async ({ page, api }) => {
    await page.goto(PAGE);
    const dialog = await openAddRule(page);
    const pattern = dialog.getByLabel("Pattern");
    const helper = dialog.locator("#rule-pattern-helper");
    const error = dialog.locator("#rule-pattern-error");

    // ALPHA's exact rule and PREFIX's together claim the three under
    // test.e2e.pub, all more specific than *.
    await pattern.fill("*");
    await expect(helper).toHaveText(/^Matches \d+ lexicons\. 3 of them follow a more specific rule\. It can't be changed later\.$/);
    await pattern.fill(PREFIX);
    await expect(helper).toHaveText("Matches 3 lexicons. 1 of them follows a more specific rule. It can't be changed later.");
    await pattern.fill("TEST.E2E.PUBOTHER.*");
    await expect(helper).toHaveText("Matches 1 lexicon. It can't be changed later.");
    await pattern.fill(BETA);
    await expect(helper).toHaveText("Matches 1 lexicon. It can't be changed later.");
    await pattern.fill("test.e2e.nothing.*");
    await expect(helper).toHaveText("Matches no lexicons. It can't be changed later.");
    await pattern.fill("com.*.foo");
    await expect(error).toHaveText("* works alone, or as a trailing .* after a prefix.");

    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toBeHidden();
    expect((await rules(api)).map((r) => r.pattern)).toEqual([ALPHA, PREFIX]);
  });

  test("the lexicon page shows the rule that governs it", async ({ page }) => {
    let tab = await publishingTab(page, BETA);
    await expect(destination(tab)).toContainText(ATTACHED_DID);
    await expect(destination(tab)).toContainText(`Handled by the ${PREFIX} rule`);
    await expect(tab.locator(".hv-setting").filter({ hasText: /^Last publish/ })).toContainText("Not published");
    // HappyView knows where BETA goes, so it gives the whole record to add.
    await expect(tab).toContainText("_lexicon.pub.e2e.test");
    await expect(tab).toContainText(`set it to did=${ATTACHED_DID}`);
    await expect(tab.getByRole("button", { name: "Check again" })).toBeVisible();
    await page.getByRole("button", { name: "Actions" }).click();
    await expect(page.getByRole("menuitem", { name: "Publish now", exact: true })).toBeVisible();
    await page.keyboard.press("Escape");

    tab = await publishingTab(page, OTHER);
    await expect(destination(tab)).toContainText("None");
    await expect(tab).toContainText("No publishing rule matches this lexicon");
    // Nothing decides OTHER's account, so only the record's name is known.
    await expect(tab).toContainText("_lexicon.pubother.e2e.test · not set");
    await expect(tab).not.toContainText("did=did:");
    await page.getByRole("button", { name: "Actions" }).click();
    await expect(page.getByRole("menuitem", { name: /publish/i })).toHaveCount(0);
  });

  test("a reader sees publishing but none of its controls", async ({ browser }) => {
    test.setTimeout(90_000);
    const reader = await createPdsAccount("reader");
    readerDid = reader.did;
    await makeUser(reader.did, ["lexicons:read"]);

    const readerApi = await adminApi(reader.did);
    const write = await createRule(readerApi, { pattern: GAMMA, target_kind: "instance" });
    expect(write.status()).toBe(403);
    await readerApi.dispose();

    const context = await signedInContext(browser, reader);
    try {
      const page = await context.newPage();
      const tab = await publishingTab(page, ALPHA);
      await expect(destination(tab)).toContainText(`Handled by the ${ALPHA} rule`);
      await expect(tab).toContainText("Changing this needs the lexicons:publish permission");
      await expect(tab.getByRole("switch")).toHaveCount(0);
      const actions = page.getByRole("button", { name: "Actions" });
      if (await actions.isVisible()) {
        await actions.click();
        await expect(page.getByRole("menuitem", { name: /publish/i })).toHaveCount(0);
        await page.keyboard.press("Escape");
      }

      await page.goto(PAGE);
      const row = ruleRow(page, ALPHA);
      await expect(row).toContainText("by hand");
      await expect(row).toContainText("Changing a rule needs the lexicons:publish permission.");
      await expect(ruleList(page).getByRole("switch")).toHaveCount(0);
      await expect(ruleList(page).getByRole("button")).toHaveCount(0);
      await expect(page.getByRole("button", { name: "Add rule" })).toBeHidden();
    } finally {
      await context.close();
    }
  });

  test("a did:web instance leaves its rules unavailable, with the reason", async ({ page, api }) => {
    await setServiceIdentityMode("did_web", { did: "did:web:localhost" });
    await page.goto(PAGE);
    await expect(fact(ruleRow(page, ALPHA), "publishes to")).toContainText(DID_WEB_REASON);

    const card = await cards(page);
    await expect(fact(card(ALPHA), "last publish")).toHaveText("Destination unavailable");

    await page.goto(PAGE);
    await ruleRow(page, ALPHA).getByRole("button", { name: `Change where ${ALPHA} publishes` }).click();
    const edit = page.getByRole("dialog", { name: `Edit the rule for ${ALPHA}` });
    await expect(edit.getByRole("radio", { name: /^This instance's account \(/ })).toBeDisabled();
    await expect(edit).toContainText(DID_WEB_REASON);
    await edit.getByRole("button", { name: "Cancel" }).click();

    for (const pattern of [ALPHA, PREFIX]) {
      await ruleRow(page, pattern).getByRole("button", { name: `Delete the rule for ${pattern}` }).click();
      await page.getByRole("dialog", { name: `Delete the rule for ${pattern}?` }).getByRole("button", { name: "Delete rule" }).click();
      await expect(ruleRow(page, pattern)).toHaveCount(0);
    }
    await expect(page.getByRole("heading", { name: "No publishing rules yet" })).toBeVisible();
    expect(await rules(api)).toEqual([]);
  });
});
