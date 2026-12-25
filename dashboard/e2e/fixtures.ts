import { writeFile } from "node:fs/promises";
import { test as base, type APIRequestContext, type BrowserContext } from "@playwright/test";
import { adminApi, createPdsAccount, makeUser, signedInContext, type Account } from "./session";

type Worker = { adminAccount: Account; adminContext: BrowserContext; api: APIRequestContext };

/**
 * Specs run as a super user signed in once per worker through the dashboard's
 * own OAuth sign-in. Each test gets a fresh page in that signed-in context,
 * and `api`, the admin API as the same account outside the browser.
 */
export const test = base.extend<object, Worker>({
  adminAccount: [
    async ({}, use) => {
      const account = await createPdsAccount("admin");
      await makeUser(account.did);
      await use(account);
    },
    { scope: "worker" },
  ],
  adminContext: [
    async ({ browser, adminAccount }, use) => {
      const context = await signedInContext(browser, adminAccount);
      await use(context);
      await context.close();
    },
    { scope: "worker", timeout: 60_000 },
  ],
  api: [
    async ({ adminAccount }, use) => {
      const api = await adminApi(adminAccount.did);
      await use(api);
      await api.dispose();
    },
    { scope: "worker" },
  ],
  page: async ({ adminContext }, use, testInfo) => {
    const page = await adminContext.newPage();
    await use(page);
    // Playwright snapshots only its own page on a failure, so this one's is written beside the trace.
    if (testInfo.status !== testInfo.expectedStatus) {
      const snapshot = await page.locator("body").ariaSnapshot({ timeout: 2_000 }).catch(() => "");
      await writeFile(testInfo.outputPath("page.txt"), `${page.url()}\n${snapshot}\n`);
    }
    await page.close();
  },
});

export { expect, type APIRequestContext, type Page } from "@playwright/test";
