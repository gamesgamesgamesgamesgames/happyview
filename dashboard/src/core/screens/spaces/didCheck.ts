/** A dialog's "Type the space's DID to confirm" (ConfirmDid.astro): the DID as its placeholder, spaces dropped as they're typed. */
export function didCheck(dialog: HTMLDialogElement, signal: AbortSignal): { input: HTMLInputElement; ask(did: string, value?: string): void } {
  const input = dialog.querySelector<HTMLInputElement>("[data-confirm-did]")!;
  input.addEventListener(
    "input",
    () => {
      const trimmed = input.value.trim();
      if (trimmed !== input.value) input.value = trimmed;
    },
    { signal },
  );
  return {
    input,
    ask(did, value = "") {
      input.placeholder = did;
      input.value = value;
    },
  };
}
