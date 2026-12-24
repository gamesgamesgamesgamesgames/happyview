import { expect, type APIRequestContext, type Page } from "@playwright/test";
import { awaitConsentOrCallback, submitPdsLogin } from "./auth-helper";
import type { Account } from "./session";

/** Setup's identity step, with the existing account chosen and confirmed. */
export async function chooseAttachedAccount(page: Page, account: Account): Promise<void> {
  await page.goto("/dashboard/setup");
  await page.getByRole("radio", { name: "Use an existing AT Protocol account" }).check();
  // A DID: `.test` handles don't resolve inside the Docker network.
  await page.getByRole("combobox", { name: "Account" }).fill(account.did);
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByRole("heading", { name: "finish setup" })).toBeVisible();
}

/** Attaches `account` through setup and its real sign-in on the PDS, up to the code it's emailed. */
export async function attachThroughSetup(page: Page, account: Account): Promise<void> {
  await chooseAttachedAccount(page, account);
  await page.getByRole("button", { name: "Sign in as the account" }).click();
  await page.waitForURL(/pds\.localhost/, { timeout: 30000 });
  await submitPdsLogin(page, account.handle, account.password);
  const outcome = await awaitConsentOrCallback(page);
  expect(outcome === "consent" || outcome === "callback", `expected the PDS consent screen or a redirect back, got ${outcome} at ${page.url()}`).toBeTruthy();
  if (outcome === "consent") await page.getByRole("button", { name: /^authorize$/i }).click();
  await page.waitForURL(/sslip\.io/, { timeout: 30000 });
  await expect(page.getByLabel("Code")).toBeVisible({ timeout: 15000 });
}

/** Signs in as the attached account again from Service Identity, through its real sign-in on the PDS. */
export async function signInAgain(page: Page, account: Account): Promise<void> {
  await page.goto("/dashboard/service-identity");
  const section = page.getByRole("region", { name: "account sign-in" });
  await section.getByRole("button", { name: "Sign in again" }).click();
  await page.waitForURL(/pds\.localhost/, { timeout: 30000 });
  await submitPdsLogin(page, account.handle, account.password);
  const outcome = await awaitConsentOrCallback(page);
  expect(outcome === "consent" || outcome === "callback", `expected the PDS consent screen or a redirect back, got ${outcome} at ${page.url()}`).toBeTruthy();
  if (outcome === "consent") await page.getByRole("button", { name: /^authorize$/i }).click();
  await page.waitForURL(/sslip\.io/, { timeout: 30000 });
  await expect(page.getByRole("region", { name: "account sign-in" }).getByRole("status")).toHaveText("Signed in again. The instance can reach the account's data server.", { timeout: 15000 });
}

/** Leaves setup finished with no identity on the network, as Skip for now does. */
export async function skipIdentity(api: APIRequestContext): Promise<void> {
  const status = await (await api.get("/admin/service-identity/setup")).json();
  const moved = await api.put("/admin/service-identity/mode", {
    data: { mode: "not_exposed", expected_mode: status.identity_mode ?? "not_exposed", ...(status.did ? { confirm_did: status.did } : {}) },
  });
  expect(moved.ok(), await moved.text()).toBeTruthy();
  const done = await api.post("/admin/service-identity/setup/complete");
  expect(done.ok(), await done.text()).toBeTruthy();
}
