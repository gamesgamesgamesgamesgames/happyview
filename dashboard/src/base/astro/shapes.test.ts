import { expect, test } from "bun:test";
import { CORE_PATHS, shell } from "../../core/shapePaths";
import { CORE_SHAPES } from "../../core/shapes";
import { rewrite, shellRewrites } from "./redirects";

test("each of core's screens has a page of its own", () => {
  const rules = shellRewrites(["/", ...CORE_SHAPES]);
  for (const [path, shape] of CORE_PATHS) expect(rewrite(rules, path)).toBe(shell(shape));
});
