import { describe, expect, it } from "bun:test";
import { AdminApiError, type AdminApi } from "../../data/api";
import type { DeclarationFile } from "../../data/types";
import { lastDeclarations, loadDeclarations } from "./editorDeclarations";

const fakeApi = (answer: (language: string, call: number) => Promise<DeclarationFile[]>) => {
  const calls: string[] = [];
  const api = {
    getEditorDeclarations: (language: string) => {
      calls.push(language);
      return answer(language, calls.length);
    },
  } as unknown as AdminApi;
  return { api, calls };
};

const file = (path: string, contents = ""): DeclarationFile => ({ path, contents });

describe("editor declarations", () => {
  it("asks again each time an editor opens, so new libraries and lexicons show up", async () => {
    const { api, calls } = fakeApi(async (_, call) => (call === 1 ? [file("happyview/db.lua")] : [file("happyview/db.lua"), file("happyview/new.lua")]));
    expect(await loadDeclarations(api, "lua")).toEqual([file("happyview/db.lua")]);
    expect(await loadDeclarations(api, "lua")).toHaveLength(2);
    expect(calls).toEqual(["lua", "lua"]);
  });

  it("shares one request between editors opening together", async () => {
    const { api, calls } = fakeApi(async () => [file("a.lua")]);
    await Promise.all([loadDeclarations(api, "lua"), loadDeclarations(api, "lua")]);
    expect(calls).toEqual(["lua"]);
  });

  it("keeps the old list when the rendering hasn't changed", async () => {
    const { api } = fakeApi(async () => [file("a.lua", "---@meta a")]);
    const first = await loadDeclarations(api, "lua");
    expect(await loadDeclarations(api, "lua")).toBe(first);
  });

  it("has none on a 404, and keeps the last rendering on another failure", async () => {
    let fail: AdminApiError | null = null;
    const { api } = fakeApi(async () => {
      if (fail) throw fail;
      return [file("a.lua")];
    });
    await loadDeclarations(api, "lua");
    fail = new AdminApiError("network", "The instance didn't answer.");
    expect(await loadDeclarations(api, "lua")).toEqual([file("a.lua")]);
    fail = new AdminApiError("not-found", "No interpreter.", { status: 404 });
    expect(await loadDeclarations(api, "lua")).toEqual([]);
    expect(lastDeclarations(api, "lua")).toEqual([]);
  });
});
