import { describe, expect, test } from "bun:test";
import { matchPath, splitHref } from "./router";

describe("splitHref", () => {
  test("separates path from query", () => {
    expect(splitHref("/benchmarks?instance=abc")).toEqual({
      path: "/benchmarks",
      search: "instance=abc",
    });
  });

  test("a bare path has an empty search", () => {
    expect(splitHref("/")).toEqual({ path: "/", search: "" });
  });

  test("a trailing question mark is not a query", () => {
    expect(splitHref("/x?")).toEqual({ path: "/x", search: "" });
  });

  test("only the first ? splits", () => {
    expect(splitHref("/x?a=1?2")).toEqual({ path: "/x", search: "a=1?2" });
  });
});

describe("matchPath", () => {
  test("a literal pattern matches only itself", () => {
    expect(matchPath("/projects", "/projects")).toEqual({});
    expect(matchPath("/projects", "/project")).toBeNull();
  });

  test("a parameter captures its segment", () => {
    expect(matchPath("/projects/:slug", "/projects/blue-sky")).toEqual({
      slug: "blue-sky",
    });
  });

  test("a parameter is decoded", () => {
    expect(matchPath("/projects/:slug", "/projects/a%20b")).toEqual({ slug: "a b" });
  });

  test("a malformed escape does not match", () => {
    expect(matchPath("/projects/:slug", "/projects/%E0%A4%A")).toBeNull();
  });

  test("segment counts must agree", () => {
    expect(matchPath("/projects/:slug", "/projects")).toBeNull();
    expect(matchPath("/projects/:slug", "/projects/a/b")).toBeNull();
  });

  test("a parameter never matches an empty segment", () => {
    expect(matchPath("/projects/:slug", "/projects/")).toBeNull();
  });

  test("a trailing slash is ignored", () => {
    expect(matchPath("/projects/:slug", "/projects/x/")).toEqual({ slug: "x" });
  });
});
