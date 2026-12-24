import { test, expect } from "./fixtures";
import { getOauthSessionTokenState, resetServiceIdentity, restoreServiceIdentity, setServiceIdentityMode, snapshotServiceIdentity } from "./auth-helper";
import { attachThroughSetup, chooseAttachedAccount, skipIdentity } from "./flows";
import { chooseAction, toastWith } from "./screen";
import { createPdsAccount, type Account } from "./session";

const PDS_URL = "http://localhost:3100";
const SCHEMA = "com.atproto.lexicon.schema";

/** The repo actions a granted scope string allows on `collection`. A PDS may
 * give back a scope in another, equivalent form: `repo:<nsid>` with no
 * `action` means every action, so a PDS can drop the defaults it was asked
 * for (Tranquil 0.9 does). */
function grantedRepoActions(scope: string, collection: string): Set<string> {
  const actions = new Set<string>();
  for (const token of scope.split(" ")) {
    if (!token.startsWith("repo:")) continue;
    const [resource, query = ""] = token.slice("repo:".length).split("?");
    if (resource !== collection && resource !== "*") continue;
    const named = new URLSearchParams(query).getAll("action");
    for (const action of named.length ? named : ["create", "update", "delete"]) actions.add(action);
  }
  return actions;
}

async function getSchemaRecord(did: string, nsid: string) {
  const url = new URL(`${PDS_URL}/xrpc/com.atproto.repo.getRecord`);
  url.searchParams.set("repo", did);
  url.searchParams.set("collection", SCHEMA);
  url.searchParams.set("rkey", nsid);
  return fetch(url);
}

test.describe("Setup, attaching an existing account", () => {
  // The publishing test reuses the session the OAuth test leaves behind.
  test.describe.configure({ mode: "serial" });

  let account: Account;

  test.beforeAll(async () => {
    account = await createPdsAccount("attach");
    await resetServiceIdentity();
  });

  test("choosing an existing account asks to sign in as it", async ({ page }) => {
    await chooseAttachedAccount(page, account);
    await expect(page.getByText(/^Sign in as .+ to let this instance change its DID document\./)).toBeVisible();
    await expect(page.getByRole("button", { name: "Sign in as the account" })).toBeVisible();
  });

  test("signing in as the account goes through the PDS and comes back for the code", async ({ page }) => {
    test.setTimeout(120_000);
    await resetServiceIdentity();
    await attachThroughSetup(page, account);

    // What the PDS granted, which is what it read from its copy of the client
    // metadata: the attached account also publishes the instance's lexicons,
    // and a copy cached without the schema scope would leave it out.
    const { scope } = await getOauthSessionTokenState(account.did);
    expect(scope?.split(" ")).toContain("atproto");
    expect([...grantedRepoActions(scope ?? "", SCHEMA)].sort()).toEqual(["create", "delete", "update"]);
  });

  test("a lexicon publishes to the attached account and unpublishes from it", async ({ page, api }) => {
    test.setTimeout(120_000);
    const nsid = `test.e2e.attached${Date.now().toString(36)}.note`;
    // Setup is still waiting for the code, which keeps the dashboard behind
    // the setup gate; finishing it here skips the code.
    const identity = await snapshotServiceIdentity();
    let ruleId: string | undefined;
    try {
      await setServiceIdentityMode("attach_account", { did: account.did, attachedAccountDid: account.did });

      const seeded = await api.post("/admin/lexicons", {
        data: { lexicon_json: { lexicon: 1, id: nsid, defs: { main: { type: "record", key: "tid", record: { type: "object", properties: {} } } } }, backfill: false },
      });
      expect(seeded.ok(), await seeded.text()).toBeTruthy();

      const created = await api.post("/admin/lexicon-publishing/rules", { data: { pattern: nsid, target_kind: "instance", auto_publish: false } });
      expect(created.status(), await created.text()).toBe(201);
      const rule = await created.json();
      ruleId = rule.id;
      expect(rule.target.available).toBe(true);
      expect(rule.target.can_unpublish).toBe(true);
      expect(rule.target.did).toBe(account.did);

      await page.goto(`/dashboard/lexicons/${nsid}/publishing`);
      const section = page.getByRole("region", { name: "publishing" });
      await expect(section).toContainText("Not published");
      await chooseAction(page, "Publish now");
      await expect(toastWith(page, "Published.")).toBeVisible({ timeout: 30000 });

      const record = await getSchemaRecord(account.did, nsid);
      expect(record.status, await record.clone().text()).toBe(200);
      const body = await record.json();
      expect(body.uri).toBe(`at://${account.did}/${SCHEMA}/${nsid}`);
      expect(body.value.$type).toBe(SCHEMA);
      expect(body.value.id).toBe(nsid);

      await chooseAction(page, "Unpublish");
      const dialog = page.getByRole("dialog", { name: `Unpublish ${nsid}?` });
      await dialog.getByRole("button", { name: "Unpublish" }).click();
      await expect(section).toContainText("Withdrawn", { timeout: 30000 });

      const gone = await getSchemaRecord(account.did, nsid);
      expect(gone.status).toBeGreaterThanOrEqual(400);
      expect(gone.status).toBeLessThan(500);
    } finally {
      // The afterAll's skip expects setup where the OAuth test left it, so
      // the identity goes back first.
      await restoreServiceIdentity(identity);
      if (ruleId) await api.delete(`/admin/lexicon-publishing/rules/${ruleId}`);
      await api.delete(`/admin/lexicons/${nsid}`);
    }
  });

  // Setup finished again, without an identity, for the projects after this one.
  test.afterAll(async ({ api }) => {
    await skipIdentity(api);
  });
});

