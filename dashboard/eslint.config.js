import tseslint from "typescript-eslint";

/**
 * src/core is the screens every dashboard built on this package shares, so it
 * imports only itself, the design system, and its own dependencies. src/base
 * is HappyView's dashboard: it imports core and itself.
 *
 * no-restricted-imports matches the import as written, not where it
 * resolves, so the rule is per directory depth: a file n folders below
 * src/core escapes it with n+1 "../".
 */

const message = "src/core imports only itself. Pass anything else in through the instance or a shell slot.";

const escapes = (depth) => ({
  "no-restricted-imports": [
    "error",
    {
      paths: [{ name: "@happyview/oauth-client-browser", message }],
      patterns: [
        // "./../.." is the same escape as "../..".
        { regex: `^(\\./)?(\\.\\./){${depth + 1},}`, message },
        { group: ["@happyview/oauth-client-browser/*"], message },
        { group: ["src/*", "/src/*"], message },
      ],
    },
  ],
});

const baseMessage = "src/base imports core and itself.";

const baseEscapes = (depth) => ({
  "no-restricted-imports": [
    "error",
    {
      patterns: [
        { regex: `^(\\./)?(\\.\\./){${depth + 1}}(?!core/)`, message: baseMessage },
        { group: ["src/*", "/src/*"], message: baseMessage },
      ],
    },
  ],
});

export default tseslint.config(
  { ignores: ["dist/**", "node_modules/**"] },
  {
    files: ["**/*.ts"],
    languageOptions: { parser: tseslint.parser },
  },
  { files: ["src/core/*.ts"], rules: escapes(0) },
  { files: ["src/core/*/*.ts"], rules: escapes(1) },
  { files: ["src/core/*/*/*.ts"], rules: escapes(2) },
  { files: ["src/core/*/*/*/*.ts"], rules: escapes(3) },
  { files: ["src/base/*.ts"], rules: baseEscapes(0) },
  { files: ["src/base/*/*.ts"], rules: baseEscapes(1) },
  { files: ["src/base/*/*/*.ts"], rules: baseEscapes(2) },
);
