import { describe, expect, test } from "bun:test";
import { parseRedirects, redirectsFile, rewrite, shellRewrites } from "./redirects";

const pages = [
  "/",
  "/projects",
  "/projects/new",
  "/projects/_",
  "/projects/_/domains",
  "/projects/_/lexicons",
  "/projects/_/lexicons/_",
  "/projects/_/lexicons/new",
  "/projects/_/lexicons/_/records/_/_",
  "/orgs/_",
];

describe("the _redirects rewrites to _ shells", () => {
  const rules = shellRewrites(pages);

  test("each shell is served for its shape, and literal segments win over placeholders", () => {
    expect(rewrite(rules, "/projects/acme")).toBe("/projects/_/index.html");
    expect(rewrite(rules, "/projects/acme/domains")).toBe("/projects/_/domains/index.html");
    expect(rewrite(rules, "/projects/acme/lexicons/new")).toBe("/projects/_/lexicons/new/index.html");
    expect(rewrite(rules, "/projects/acme/lexicons/app.bsky.feed.post")).toBe("/projects/_/lexicons/_/index.html");
    expect(rewrite(rules, "/projects/acme/lexicons/a.b/records/did:plc:x/3k")).toBe("/projects/_/lexicons/_/records/_/_/index.html");
    expect(rewrite(rules, "/orgs/did:plc:x/")).toBe("/orgs/_/index.html");
    expect(rewrite(rules, "/projects/new")).toBe("/projects/new/index.html");
  });

  test("anything else falls back to the app's index, as --spa did", () => {
    expect(rewrite(rules, "/callback")).toBe("/index.html");
    expect(rewrite(rules, "/groups/did:plc:x/deleted")).toBe("/index.html");
    expect(rewrite(shellRewrites(["/"]), "/projects/acme/lexicons")).toBe("/index.html");
  });

  test("the file round-trips, with the fallback last", () => {
    const file = redirectsFile(rules);
    expect(file.trimEnd().split("\n").at(-1)).toBe("/* /index.html 200");
    expect(file).toContain("/projects/:p1/lexicons/new /projects/_/lexicons/new/index.html 200\n");
    expect(file.indexOf("lexicons/new ")).toBeLessThan(file.indexOf("lexicons/:p2 "));
    expect(parseRedirects(`# shells\n${file}`)).toEqual(rules);
  });

  test("a site under a root has every rule under it", () => {
    const file = redirectsFile(shellRewrites(["/lexicons/_"]), "/dashboard");
    expect(file).toBe("/dashboard/lexicons/:p1 /dashboard/lexicons/_/index.html 200\n/dashboard/* /dashboard/index.html 200\n");
  });
});
