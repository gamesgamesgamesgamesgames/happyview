import { expect, test } from "bun:test";
import { withDom } from "../../testing/dom";

withDom();

test("the sign-in comes back to an absolute address on this origin, without its fragment", async () => {
  const { here } = await import("./setupSection");
  window.history.replaceState(null, "", "/dashboard/setup?step=finish#top");
  expect(here()).toBe("http://localhost/dashboard/setup?step=finish");
});
