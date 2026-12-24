import { test, expect, type APIRequestContext, type Page } from "./fixtures";
import { awaitConsentOrCallback, restoreServiceIdentity, setServiceIdentityMode, snapshotServiceIdentity, submitPdsLogin } from "./auth-helper";
import { chooseAction, fact, lexiconCards, toastWith } from "./screen";
import { createPdsAccount, PDS_PASSWORD, type Account } from "./session";

const PDS_URL = "http://localhost:3100";
const SCHEMA = "com.atproto.lexicon.schema";
const SCOPES = `atproto repo:${SCHEMA}?action=create&action=update&action=delete`;

const NOTE = "test.e2e.lexpub.note";
// Covered by the same rule but never published by hand, so a reconcile
// that runs is visible next to the withdrawn lexicon it must leave alone.
const DRAFT = "test.e2e.lexpub.draft";
// Covered by nothing.
const ASIDE = "test.e2e.lexpubaside.thing";
const PATTERN = "test.e2e.lexpub.*";

function lexicon(id: string, description?: string) {
  return {
    lexicon: 1,
    id,
    ...(description ? { description } : {}),
    defs: {
      main: {
        type: "record",
        key: "tid",
        record: { type: "object", properties: { text: { type: "string" } } },
      },
    },
  };
}

async function getSchemaRecord(did: string, nsid: string) {
  const url = new URL(`${PDS_URL}/xrpc/com.atproto.repo.getRecord`);
  url.searchParams.set("repo", did);
  url.searchParams.set("collection", SCHEMA);
  url.searchParams.set("rkey", nsid);
  return fetch(url);
}

async function overviewEntry(api: APIRequestContext, nsid: string) {
  const resp = await api.get("/admin/lexicon-publishing");
  expect(resp.ok()).toBeTruthy();
  const { lexicons } = await resp.json();
  return lexicons.find((l: { nsid: string }) => l.nsid === nsid);
}

const lexiconCardsHere = (page: Page) => lexiconCards(page, "test.e2e.lexpub", NOTE);

const lastPublish = (card: ReturnType<Awaited<ReturnType<typeof lexiconCardsHere>>>) => fact(card, "last publish");

/** A lexicon's own page, at its Publishing tab. */
async function openPublishing(page: Page, nsid: string) {
  await page.goto(`/dashboard/lexicons/${nsid}/publishing`);
  const section = page.getByRole("region", { name: "publishing" });
  await expect(section).toBeVisible();
  return section;
}

/**
 * A lexicon published into a real linked repo on a real PDS, through the
 * dashboard: publish, republish after an edit, and a withdrawal that
 * auto-publish has to respect.
 */
test.describe("Lexicon publishing, real linked repo", () => {
  test.describe.configure({ mode: "serial", timeout: 180_000 });

  let account: Account;
  let grantId: string;
  let inviteToken: string;
  let ruleId: string;
  let identity: Awaited<ReturnType<typeof snapshotServiceIdentity>>;

  test.beforeAll(async ({ api }) => {
    // did:web completes setup without offering the instance as a destination.
    identity = await snapshotServiceIdentity();
    await setServiceIdentityMode("did_web", { did: "did:web:localhost" });
    account = await createPdsAccount("lexpub");

    for (const id of [NOTE, DRAFT, ASIDE]) {
      const resp = await api.post("/admin/lexicons", { data: { lexicon_json: lexicon(id), backfill: false } });
      expect(resp.ok(), `seed ${id}: ${await resp.text()}`).toBeTruthy();
    }

    const created = await api.post("/admin/linked-repos", { data: { reason: "e2e lexicon publishing", scopes: SCOPES } });
    expect(created.ok(), `create grant: ${await created.text()}`).toBeTruthy();
    grantId = (await created.json()).id;

    const invited = await api.post(`/admin/linked-repos/${grantId}/invite`, { data: {} });
    expect(invited.ok()).toBeTruthy();
    inviteToken = (await invited.json()).invite_url.split("token=")[1];
  });

  test.afterAll(async ({ api }) => {
    // Later projects depend on the identity, so it goes back before any
    // other cleanup can fail and skip it. Undefined means the snapshot was
    // never taken, and restoring that would delete the identity outright.
    try {
      if (identity !== undefined) await restoreServiceIdentity(identity);
    } finally {
      if (ruleId) await api.delete(`/admin/lexicon-publishing/rules/${ruleId}`);
      for (const id of [NOTE, DRAFT, ASIDE]) await api.delete(`/admin/lexicons/${id}`);
      if (grantId) await api.delete(`/admin/linked-repos/${grantId}`);
    }
  });

  test("the account links through a real authorization", async ({ page }) => {
    await page.goto(`/auth/linked-repo/start?token=${inviteToken}`);
    await expect(page).toHaveURL(/\/link\/start\/?\?token=/);
    await expect(page.getByText(SCHEMA).first()).toBeVisible({ timeout: 15000 });

    // A DID rather than the handle: `.test` names do not resolve inside the
    // Docker network.
    await page.getByPlaceholder("you.bsky.social").fill(account.did);
    await page.getByRole("button", { name: "Continue" }).click();

    await page.waitForURL(/pds\.localhost/, { timeout: 60000 });
    await submitPdsLogin(page, account.handle, PDS_PASSWORD);

    const outcome = await awaitConsentOrCallback(page);
    expect(outcome === "consent" || outcome === "callback", `expected the PDS consent screen or a redirect back, got ${outcome} at ${page.url()}`).toBeTruthy();
    if (outcome === "consent") await page.getByRole("button", { name: /^authorize$/i }).click();
    await page.waitForURL(/\/link\/result/, { timeout: 60000 });
    expect(new URL(page.url()).searchParams.get("status")).toBe("success");
  });

  test("a rule sends the lexicon to the linked repo", async ({ page, api }) => {
    const resp = await api.post("/admin/lexicon-publishing/rules", {
      data: { pattern: PATTERN, target_kind: "linked_repo", linked_repo_id: grantId, auto_publish: false },
    });
    expect(resp.status(), await resp.text()).toBe(201);
    const rule = await resp.json();
    ruleId = rule.id;
    expect(rule.target.available).toBe(true);
    expect(rule.target.can_unpublish).toBe(true);
    expect(rule.target.did).toBe(account.did);

    const card = await lexiconCardsHere(page);
    await expect(lastPublish(card(NOTE))).toHaveText("Not published");
    await expect(lastPublish(card(ASIDE))).toHaveText("No rule");

    const section = await openPublishing(page, NOTE);
    await expect(section).toContainText(`Handled by the ${PATTERN} rule`);
  });

  test("Publish writes the schema record to the PDS", async ({ page, api }) => {
    await openPublishing(page, NOTE);
    await chooseAction(page, "Publish now");
    await expect(toastWith(page, "Published.")).toBeVisible({ timeout: 30000 });

    const record = await getSchemaRecord(account.did, NOTE);
    expect(record.status, await record.clone().text()).toBe(200);
    const body = await record.json();
    expect(body.uri).toBe(`at://${account.did}/${SCHEMA}/${NOTE}`);
    expect(body.value.$type).toBe(SCHEMA);
    expect(body.value.id).toBe(NOTE);
    expect(body.value.lexicon).toBe(1);
    expect(body.value.defs).toEqual(lexicon(NOTE).defs);

    // The CID HappyView computed is the one the PDS stored.
    const entry = await overviewEntry(api, NOTE);
    expect(entry.status).toBe("current");
    expect(entry.publication.did).toBe(account.did);
    expect(entry.publication.cid).toBe(body.cid);

    await page.getByRole("button", { name: "Actions" }).click();
    await expect(page.getByRole("menuitem", { name: "Republish" })).toBeVisible();
    await expect(page.getByRole("menuitem", { name: "Unpublish" })).toBeVisible();
    await page.keyboard.press("Escape");

    const card = await lexiconCardsHere(page);
    await expect(lastPublish(card(NOTE)).locator("time")).toBeVisible();
    await expect(lastPublish(card(DRAFT))).toHaveText("Not published");
  });

  test("the publishing tab names the DNS record to add", async ({ page }) => {
    const section = await openPublishing(page, NOTE);
    await expect(section).toContainText("_lexicon.lexpub.e2e.test");
    await expect(section).toContainText(`set it to did=${account.did}`);
    await expect(section).toContainText("It covers all 2 lexicons under lexpub.e2e.test here.");
    await expect(section.getByText("missing", { exact: true })).toBeVisible();
  });

  test("an edit makes it outdated, and Republish updates the record", async ({ page, api }) => {
    const description = "A note, now described.";
    const edit = await api.post("/admin/lexicons", { data: { lexicon_json: lexicon(NOTE, description), backfill: false } });
    expect(edit.ok(), await edit.text()).toBeTruthy();

    const card = await lexiconCardsHere(page);
    await expect(lastPublish(card(NOTE))).toContainText("this lexicon has unpublished changes");

    const section = await openPublishing(page, NOTE);
    await expect(section).toContainText("this lexicon has unpublished changes");
    await chooseAction(page, "Republish");
    await expect(section).not.toContainText("this lexicon has unpublished changes", { timeout: 30000 });

    const body = await (await getSchemaRecord(account.did, NOTE)).json();
    expect(body.value.description).toBe(description);
    expect(body.value.$type).toBe(SCHEMA);
    expect((await overviewEntry(api, NOTE)).publication.cid).toBe(body.cid);
  });

  test("Unpublish deletes the record and auto-publish leaves it withdrawn", async ({ page, api }) => {
    const section = await openPublishing(page, NOTE);
    await chooseAction(page, "Unpublish");
    const dialog = page.getByRole("dialog", { name: `Unpublish ${NOTE}?` });
    await expect(dialog).toContainText(new RegExp(`from (${account.did}|@?${account.handle})`));
    await dialog.getByRole("button", { name: "Unpublish" }).click();
    await expect(section).toContainText("Withdrawn", { timeout: 30000 });

    const gone = await getSchemaRecord(account.did, NOTE);
    expect(gone.status).toBeGreaterThanOrEqual(400);
    expect(gone.status).toBeLessThan(500);

    await page.goto("/dashboard/publishing");
    const auto = page.getByRole("switch", { name: /^Publish automatically ?: test\.e2e\.lexpub\.\*$/ });
    await auto.click();
    await expect(auto).toBeChecked();

    // The reconcile the switch starts publishes DRAFT, which shows it ran,
    // and must skip NOTE.
    await expect.poll(async () => (await overviewEntry(api, DRAFT)).status, { timeout: 30000 }).toBe("current");
    expect((await getSchemaRecord(account.did, DRAFT)).status).toBe(200);
    await page.waitForTimeout(3000);
    const still = await getSchemaRecord(account.did, NOTE);
    expect(still.status).toBeGreaterThanOrEqual(400);
    const entry = await overviewEntry(api, NOTE);
    expect(entry.status).toBe("withdrawn");
    expect(entry.publication.withdrawn_at).toEqual(expect.any(String));

    const card = await lexiconCardsHere(page);
    await expect(lastPublish(card(NOTE))).toHaveText("Withdrawn");
    await expect(lastPublish(card(DRAFT)).locator("time")).toBeVisible();
  });
});
