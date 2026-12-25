// Monaco internals HappyUI uses that ship without type declarations.
declare module "monaco-editor/editor/contrib/toggleTabFocusMode/browser/toggleTabFocusMode";
declare module "monaco-editor/editor/browser/config/tabFocus" {
  export const TabFocus: { getTabFocusMode(): boolean; setTabFocusMode(on: boolean): void };
}
