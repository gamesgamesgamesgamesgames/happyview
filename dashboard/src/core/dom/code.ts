import type { CodeLanguage, Token } from "../ui/code/highlight";
import { h } from "./h";

let blocks = 0;

/**
 * The DS CodeBlock, drawn at runtime: a raised head naming the block, then
 * the code with line numbers, plain at first and coloured once Shiki has loaded.
 * `marks` marks lines with issues.
 */
export function codeView(text: string, label: string, { marks, language = "json" }: { marks?: Map<number, "error" | "warning">; language?: CodeLanguage } = {}): HTMLElement {
  const source = text.replace(/\n$/, "");
  const lines = source.split("\n");
  const code = h("code");
  const draw = (tokens: Token[][] | null) =>
    code.replaceChildren(
      ...lines.map((line, i) => {
        const row = h("span", { class: "hv-code-line", "data-mark": marks?.get(i + 1) }, h("span", { class: "hv-code-gutter", "aria-hidden": "true" }, String(i + 1)));
        const coloured = tokens?.[i];
        if (coloured) {
          for (const token of coloured) {
            const span = h("span", { class: "hv-token" }, token.content);
            if (token.light) span.style.setProperty("--shiki-light", token.light);
            if (token.dark) span.style.setProperty("--shiki-dark", token.dark);
            row.append(span);
          }
          if (coloured.length === 0) row.append(" ");
        } else row.append(line || " ");
        row.append("\n");
        return row;
      }),
    );
  draw(null);
  void import("../ui/code/highlight")
    .then(({ tokenize }) => tokenize(source, language))
    .then((tokens) => tokens && draw(tokens))
    .catch(() => {});
  const labelId = `code-view-${(blocks += 1)}`;
  return h("figure", { class: "hv-code" }, h("figcaption", { class: "hv-code-head" }, h("span", { id: labelId }, label)), h("pre", { tabindex: "0", "aria-labelledby": labelId }, code));
}
