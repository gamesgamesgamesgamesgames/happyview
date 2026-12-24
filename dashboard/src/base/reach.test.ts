import { afterEach, describe, expect, jest, test } from "bun:test";
import { branding, brandingOf, reach, reachInstance, reachNow, retryDelay, unreached } from "./reach";

const realFetch = globalThis.fetch;
afterEach(() => {
  jest.useRealTimers();
  globalThis.fetch = realFetch;
  reach.set({ status: "reaching" });
  branding.set({ appName: null, logoUrl: null });
});

const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

describe("reaching the instance", () => {
  test("a 421 is a host the instance doesn't serve; anything else is unreachable", () => {
    expect(unreached(421, "http://localhost:3000", "")).toEqual({ kind: "unknown-host", host: "localhost:3000", localhost: true });
    expect(unreached(421, "https://hv.example/hv", "")).toEqual({ kind: "unknown-host", host: "hv.example", localhost: false });
    expect(unreached(502, "https://hv.example", "The server answered 502.")).toEqual({ kind: "unreachable", detail: "The server answered 502." });
    expect(unreached(null, "https://hv.example", "Failed to fetch")).toEqual({ kind: "unreachable", detail: "Failed to fetch" });
  });

  test("retries back off from a second, doubling, up to 30", () => {
    expect([0, 1, 2, 3, 4, 5, 9].map(retryDelay)).toEqual([1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000]);
  });

  test("the logo resolves against the instance and has to be safe to load", () => {
    expect(brandingOf({ app_name: " Cartridge ", logo_url: "https://hv.example/settings/logo" }, "https://hv.example")).toEqual({ appName: "Cartridge", logoUrl: "https://hv.example/settings/logo" });
    expect(brandingOf({ logo_url: "/settings/logo" }, "https://hv.example/hv/")).toEqual({ appName: null, logoUrl: "https://hv.example/settings/logo" });
    expect(brandingOf({ logo_url: "javascript:alert(1)" }, "https://hv.example").logoUrl).toBeNull();
    expect(brandingOf({ logo_url: "http://cdn.example/logo.png" }, "https://hv.example").logoUrl).toBeNull();
    expect(brandingOf({ logo_url: "http://127.0.0.1:3000/settings/logo" }, "http://127.0.0.1:3000").logoUrl).toBe("http://127.0.0.1:3000/settings/logo");
    expect(brandingOf({ app_name: "", logo_url: null }, "https://hv.example")).toEqual({ appName: null, logoUrl: null });
  });

  test("an answer carries the branding and lets the dashboard go on", async () => {
    const asked: string[] = [];
    globalThis.fetch = (async (url: string) => {
      asked.push(url);
      return new Response(JSON.stringify({ app_name: "Cartridge", logo_url: null }), { status: 200 });
    }) as unknown as typeof fetch;
    let went = false;
    reachInstance("https://hv.example/hv/", () => (went = true));
    await settle();
    expect(asked).toEqual(["https://hv.example/hv/config"]);
    expect(went).toBe(true);
    expect(reach.get()).toEqual({ status: "reached" });
    expect(branding.get().appName).toBe("Cartridge");
  });

  test("a host the instance doesn't serve isn't asked again, and Try again does nothing for it", async () => {
    let calls = 0;
    globalThis.fetch = (async () => {
      calls += 1;
      return new Response("Unknown host", { status: 421 });
    }) as unknown as typeof fetch;
    reachInstance("http://localhost:3000", () => {});
    await settle();
    reachNow();
    await settle();
    expect(calls).toBe(1);
    expect(reach.get()).toMatchObject({ status: "unreached", failure: { kind: "unknown-host", localhost: true } });
  });

  test("an unreachable instance can be tried again at once, and opens once it answers", async () => {
    let up = false;
    let calls = 0;
    globalThis.fetch = (async () => {
      calls += 1;
      if (!up) throw new TypeError("Failed to fetch");
      return new Response("{}", { status: 200 });
    }) as unknown as typeof fetch;
    let went = false;
    reachInstance("https://hv.example", () => (went = true));
    await settle();
    expect(reach.get()).toEqual({ status: "unreached", failure: { kind: "unreachable", detail: "Failed to fetch" }, retrying: false });
    up = true;
    reachNow();
    expect(reach.get()).toMatchObject({ retrying: true });
    await settle();
    expect(calls).toBe(2);
    expect(went).toBe(true);
  });

  test("a retry and Try again both out at once open the dashboard once", async () => {
    jest.useFakeTimers();
    const answers: ((response: Response) => void)[] = [];
    let calls = 0;
    globalThis.fetch = (() => (++calls === 1 ? Promise.reject(new TypeError("Failed to fetch")) : new Promise((done) => answers.push(done)))) as unknown as typeof fetch;
    let went = 0;
    reachInstance("https://hv.example", () => went++);
    for (let i = 0; i < 5; i++) await Promise.resolve();
    jest.advanceTimersByTime(1_000);
    reachNow();
    expect(answers.length).toBe(2);
    for (const answer of answers) answer(new Response("{}", { status: 200 }));
    for (let i = 0; i < 10; i++) await Promise.resolve();
    expect(went).toBe(1);
  });
});
