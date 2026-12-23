/** A copy button from a template holding the DS CopyButton. */
export function copyButton(template: HTMLTemplateElement, value: string, label: string): DocumentFragment {
  const copy = template.content.cloneNode(true) as DocumentFragment;
  const button = copy.querySelector<HTMLButtonElement>("[data-hv-copy]")!;
  button.dataset.hvCopy = value;
  button.setAttribute("aria-label", label);
  button.dataset.tooltip = label;
  return copy;
}
