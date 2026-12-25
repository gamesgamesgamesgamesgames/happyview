import { describe, expect, test } from "bun:test";
import { withDom } from "../../core/testing/dom";
import { keepReturn, safeReturn, takeReturn } from "./returnTo";

withDom();

const origin = "https://hv.example";

describe("landing after sign-in", () => {
  test("only a page on this origin, within the dashboard, comes back", () => {
    expect(safeReturn("/dashboard/plugins/add/did:plc:x/meili?version=1.2.0", "/dashboard", origin)).toBe("/dashboard/plugins/add/did:plc:x/meili?version=1.2.0");
    expect(safeReturn("/projects/cartridge/plugins/add/did:plc:x/meili#top", "", origin)).toBe("/projects/cartridge/plugins/add/did:plc:x/meili#top");
    for (const path of ["https://evil.example/x", "//evil.example/x", "/\\evil.example", "/\t/evil.example", "javascript:alert(1)", "dashboard/x", "/admin/me", "/dashboardx/y", "/dashboard", "/dashboard/", "/dashboard/callback"]) {
      expect([path, safeReturn(path, "/dashboard", origin)]).toEqual([path, null]);
    }
    expect(safeReturn("/", "", origin)).toBeNull();
    expect(safeReturn("/callback", "", origin)).toBeNull();
  });

  test("a kept page is given back once, and not once it's old", () => {
    keepReturn("/dashboard/jobs", 1_000);
    expect(takeReturn("/dashboard", origin, 2_000)).toBe("/dashboard/jobs");
    expect(takeReturn("/dashboard", origin, 2_000)).toBeNull();
    keepReturn("/dashboard/jobs", 1_000);
    expect(takeReturn("/dashboard", origin, 1_000 + 16 * 60_000)).toBeNull();
    keepReturn("https://evil.example/", 1_000);
    expect(takeReturn("/dashboard", origin, 2_000)).toBeNull();
  });
});
