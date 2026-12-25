import { afterEach, expect, test } from "bun:test";
import type { HappyViewBrowserClient } from "@happyview/oauth-client-browser";
import { withDom } from "../../core/testing/dom";
import { createSession } from "./session";

withDom();
afterEach(() => window.history.replaceState(null, "", "/"));

test("a fresh sign-in keeps ClientRouter's history entry when the callback's query is cleared", async () => {
  window.history.replaceState({ index: 0, scrollX: 0, scrollY: 0 }, "", "/callback?state=s&code=c");
  const client = {
    init: async () => {
      window.history.replaceState(null, "", window.location.pathname);
      return undefined;
    },
  } as unknown as HappyViewBrowserClient;
  const session = createSession({ client: () => client, gate: async () => undefined }, "/");
  session.start();
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(session.state.get()).toEqual({ status: "signed-out" });
  expect(window.history.state).toEqual({ index: 0, scrollX: 0, scrollY: 0 });
  expect(window.location.search).toBe("");
});
