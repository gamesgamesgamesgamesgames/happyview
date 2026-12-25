import { GlobalRegistrator } from "@happy-dom/global-registrator";
import { afterAll, beforeAll } from "bun:test";

/** A DOM for this test file only: the rest of the suite runs without one, as some of it checks. */
export function withDom(): void {
  beforeAll(() => GlobalRegistrator.register({ url: "http://localhost/" }));
  afterAll(() => GlobalRegistrator.unregister());
}
