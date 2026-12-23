import { expect, test } from "bun:test";
import { AdminApiError, type AdminApi } from "../../core/data/api";
import { admission, admit, isNotAUser, setupDone } from "./admission";

const api = (status: () => Promise<{ complete: boolean }>) => ({ identitySetup: { status } }) as unknown as AdminApi;

const settled = () => new Promise((resolve) => setTimeout(resolve, 0));

test("only a 403 that says so is a refusal", () => {
  expect(isNotAUser(new AdminApiError("forbidden", "not a user", { status: 403 }))).toBe(true);
  expect(isNotAUser(new AdminApiError("forbidden", "Missing permission: settings:manage", { status: 403 }))).toBe(false);
  expect(isNotAUser(new Error("not a user"))).toBe(false);
});

test("a refused account is shown the refusal", async () => {
  admit(api(() => Promise.reject(new AdminApiError("forbidden", "not a user", { status: 403 }))), "did:plc:alice");
  expect(admission.get()).toEqual({ status: "checking" });
  await settled();
  expect(admission.get()).toEqual({ status: "refused", did: "did:plc:alice" });
});

test("an admin who can't read the status is let in without a setup answer", async () => {
  admit(api(() => Promise.reject(new AdminApiError("forbidden", "Missing permission: settings:manage", { status: 403 }))), "did:plc:alice");
  await settled();
  expect(admission.get()).toEqual({ status: "in", setupComplete: null });
});

test("setup to finish, then finished", async () => {
  admit(api(() => Promise.resolve({ complete: false })), "did:plc:alice");
  await settled();
  expect(admission.get()).toEqual({ status: "in", setupComplete: false });
  setupDone();
  expect(admission.get()).toEqual({ status: "in", setupComplete: true });
});

test("only the latest check counts", async () => {
  let finish: (value: { complete: boolean }) => void = () => undefined;
  admit(api(() => new Promise((resolve) => (finish = resolve))), "did:plc:alice");
  admit(api(() => Promise.resolve({ complete: true })), "did:plc:bob");
  await settled();
  finish({ complete: false });
  await settled();
  expect(admission.get()).toEqual({ status: "in", setupComplete: true });
});

test("a new adapter on the connection is checked again (parity audit, Dec 23)", async () => {
  const { instance } = await import("./instance");
  instance.set({ api: api(() => Promise.reject(new AdminApiError("unavailable", "not yet"))), viewerDid: "did:plc:alice" });
  await settled();
  expect(admission.get()).toEqual({ status: "in", setupComplete: null });
  const replaced = api(() => Promise.resolve({ complete: false }));
  instance.set({ api: replaced, viewerDid: "did:plc:alice" });
  await settled();
  expect(admission.get()).toEqual({ status: "in", setupComplete: false });
  instance.set({ api: replaced, viewerDid: "did:plc:alice", spaceInspector: true });
  expect(admission.get()).toEqual({ status: "in", setupComplete: false });
  instance.set(undefined);
});
