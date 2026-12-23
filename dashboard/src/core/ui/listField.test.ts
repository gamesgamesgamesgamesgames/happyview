import { expect, test } from "bun:test";
import { withDom } from "../testing/dom";
import { listField } from "./listField";

withDom();

const mount = () => {
  const seen: string[][] = [];
  const field = listField({ label: "accounts", itemLabel: (i) => `Account ${i + 1}`, placeholder: "did:plc:…", onChange: (rows) => seen.push(rows) });
  document.body.replaceChildren(field.element);
  const inputs = () => [...field.element.querySelectorAll("input")];
  const type = (i: number, value: string) => {
    inputs()[i]!.value = value;
    inputs()[i]!.dispatchEvent(new Event("input", { bubbles: true }));
  };
  return { field, inputs, type, seen };
};

test("typing in the last row opens another, and only the last row has the placeholder", () => {
  const { field, inputs, type } = mount();
  type(0, "alice.example.com");
  expect(field.get()).toEqual(["alice.example.com", ""]);
  expect(inputs().map((i) => i.placeholder)).toEqual(["", "did:plc:…"]);
  expect(field.element.querySelector("label")!.textContent).toBe("Account 1");
});

test("× removes a row and names what it removes", () => {
  const { field, type } = mount();
  type(0, "alice.example.com");
  type(1, "bob.example.com");
  const remove = field.element.querySelector<HTMLButtonElement>("[aria-label='Remove alice.example.com']")!;
  remove.click();
  expect(field.get()).toEqual(["bob.example.com", ""]);
  expect(document.activeElement).toBe(field.element.querySelectorAll("input")[0]!);
});

test("a pasted list becomes rows", () => {
  const { field, inputs } = mount();
  const paste = new Event("paste", { bubbles: true, cancelable: true }) as Event & { clipboardData: { getData: () => string } };
  paste.clipboardData = { getData: () => "a.example.com, b.example.com\nc.example.com" };
  inputs()[0]!.dispatchEvent(paste);
  expect(paste.defaultPrevented).toBe(true);
  expect(field.get()).toEqual(["a.example.com", "b.example.com", "c.example.com", ""]);
});

test("Backspace in an empty row joins the one above and focuses it", () => {
  const { field, inputs, type } = mount();
  type(0, "a");
  type(1, "b");
  type(1, "");
  // An emptied row stays where it was.
  expect(field.get()).toEqual(["a", "", ""]);
  field.set(["a", "", "c", ""]);
  inputs()[1]!.dispatchEvent(new KeyboardEvent("keydown", { key: "Backspace", bubbles: true, cancelable: true }));
  expect(field.get()).toEqual(["a", "c", ""]);
  expect(document.activeElement).toBe(inputs()[0]!);
});
