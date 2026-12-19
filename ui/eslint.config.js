// ESLint for the Komodo UI: `npm run lint` (after `npm run lint:install`).
//
// ESLint and its plugins are installed in `./lint`, a package of their
// own: the UI builds with TypeScript 7, which has no JavaScript API,
// and typescript-eslint parses with TypeScript up to 6.0, installed
// there for parsing only. No rule here needs type information, so the
// two TypeScript versions don't have to match. The config stays in
// the UI directory, ESLint doesn't lint files above its config file.
import { createRequire } from "node:module";

const lintRequire = createRequire(
  new URL("./lint/package.json", import.meta.url),
);
const load = (name) => {
  const module = lintRequire(name);
  return module.default ?? module;
};

const js = load("@eslint/js");
const { defineConfig } = lintRequire("eslint/config");
const reactHooks = load("eslint-plugin-react-hooks");
const globals = load("globals");
const tseslint = load("typescript-eslint");

export default defineConfig([
  {
    ignores: ["dist/**", "public/**", "lint/**", "node_modules/**"],
  },
  {
    files: ["src/**/*.{ts,tsx}"],
    extends: [js.configs.recommended, tseslint.configs.recommended],
    plugins: { "react-hooks": reactHooks },
    languageOptions: {
      ecmaVersion: 2023,
      globals: globals.browser,
    },
    rules: {
      "react-hooks/rules-of-hooks": "error",
      "react-hooks/exhaustive-deps": "warn",
      // Allows the `onChange && onChange(value)` idiom.
      "@typescript-eslint/no-unused-expressions": [
        "error",
        { allowShortCircuit: true, allowTernary: true },
      ],
      // A plain `useMutation` keeps its params and answer in the hook
      // and the mutation cache after it settled: the app's requests go
      // through `useWrite` / `useExecute` (lib/hooks.ts) or mogh_ui's
      // `useSecretMutation`, which forget them. The editors are
      // components/monaco-editor.tsx's, which configures Monaco for
      // Komodo when the first one mounts.
      "no-restricted-imports": [
        "error",
        {
          paths: [
            {
              name: "@tanstack/react-query",
              importNames: ["useMutation"],
              message:
                "Use useWrite / useExecute (lib/hooks.ts) or mogh_ui's useSecretMutation, which forget a settled request's params and answer.",
            },
            {
              name: "mogh_ui",
              importNames: ["MonacoEditor"],
              message:
                "Use MonacoEditor from @/components/monaco-editor, which configures Monaco for Komodo (compose schema, Action declarations) when the first editor mounts.",
            },
          ],
        },
      ],
    },
  },
]);
