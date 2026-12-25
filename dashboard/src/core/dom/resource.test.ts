import { describe, expect, test } from "bun:test";
import { AdminApiError } from "../data/api";
import { withDom } from "../testing/dom";
import { clearKept, failed, keptFor, pending, resource } from "./resource";

withDom();

const tick = () => new Promise((done) => setTimeout(done, 0));
const signal = new AbortController().signal;

describe("resource", () => {
  test("loads, and a failed reload keeps what's shown and says why", async () => {
    let fail = false;
    let changes = 0;
    const r = resource(() => (fail ? Promise.reject(new Error("Timed out")) : Promise.resolve([1])), () => changes++, signal);
    expect(r.get().status).toBe("loading");
    await tick();
    expect(r.get()).toMatchObject({ status: "ready", data: [1], failures: 0 });
    fail = true;
    r.reload();
    await tick();
    expect(r.get()).toMatchObject({ status: "ready", data: [1], stale: "Timed out", failures: 1 });
    expect(changes).toBe(2);
  });

  test("a refusal replaces what's shown", async () => {
    let refuse = false;
    const r = resource(() => (refuse ? Promise.reject(new AdminApiError("forbidden", "No.")) : Promise.resolve(1)), () => {}, signal);
    await tick();
    refuse = true;
    r.reload();
    await tick();
    expect(r.get()).toMatchObject({ status: "error", kind: "forbidden", message: "No." });
  });

  test("retrying a failure shows loading again, and an answer overtaken by a newer one is dropped", async () => {
    const answers: ((value: number) => void)[] = [];
    let first = true;
    const r = resource(
      () => {
        if (first) {
          first = false;
          return Promise.reject(new Error("Down"));
        }
        return new Promise<number>((done) => answers.push(done));
      },
      () => {},
      signal,
    );
    await tick();
    expect(r.get().status).toBe("error");
    r.reload();
    expect(r.get().status).toBe("loading");
    r.reload();
    answers[1]!(2);
    answers[0]!(1);
    await tick();
    expect(r.get()).toMatchObject({ status: "ready", data: 2 });
  });

  test("a kept answer shows at once on a return visit", async () => {
    clearKept();
    keptFor("/projects/a").set("labelers", ["kept"]);
    const r = resource(() => new Promise(() => {}), () => {}, signal, { basePath: "/projects/a", key: "labelers" });
    expect(r.get()).toMatchObject({ status: "ready", data: ["kept"] });
    clearKept();
  });

  test("nothing changes once the page has gone", async () => {
    const controller = new AbortController();
    let changes = 0;
    const r = resource(() => Promise.resolve(1), () => changes++, controller.signal);
    controller.abort();
    await tick();
    expect(r.get().status).toBe("loading");
    expect(changes).toBe(0);
  });
});

describe("failed", () => {
  test("a failure says what didn't load and offers Try again", () => {
    let retried = false;
    const state = failed("labelers", { status: "error", kind: "network", message: "Offline.", failures: 1 }, () => (retried = true));
    expect(state.querySelector(".hv-state-title")!.textContent).toBe("Couldn't load labelers");
    state.querySelector("button")!.click();
    expect(retried).toBe(true);
  });

  test("a refusal has a lock and no retry; signed out asks to sign in again", () => {
    const state = failed("labelers", { status: "error", kind: "unauthorized", message: "x", failures: 1 }, () => {});
    expect(state.className).toBe("hv-state hv-state--refused");
    expect(state.textContent).toContain("You've been signed out");
    expect(state.textContent).toContain("Sign in again to see labelers.");
    expect(state.querySelector("button")).toBeNull();
  });

  test("pending draws loading rows until the load is ready", () => {
    expect(pending({ status: "loading" }, "labelers", () => {})!.textContent).toBe("Loading labelers…");
    expect(pending({ status: "ready", data: 1, failures: 0 }, "labelers", () => {})).toBeNull();
  });
});
