import { expect, test } from "bun:test";
import { badge, breakAtDots } from "../dom/bits";
import { withDom } from "./dom";

withDom();

test("DOM helpers build the design system's markup", () => {
  expect(badge("running", "success").outerHTML).toBe('<span class="hv-badge hv-badge--success">running</span>');
  const title = document.createElement("h1");
  title.append(...breakAtDots("studio.example.com"));
  expect(title.innerHTML).toBe("studio.<wbr>example.<wbr>com");
});
