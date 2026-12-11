// The files of the client Core serves under `/client` which the Action
// editor loads for its type hints (src/monaco.ts). They are written by
// fix_public_client.mjs: the client's own modules, and the declarations
// of mogh_auth_client's modules beside them, which the client's
// declarations import as `./mogh_auth_client.<module>.js`.
//
// A mogh_auth_client release can add a module (as `signature` was, with
// signing keys). fix_public_client.test.mjs fails until it is listed
// here, and Core's test until it is in its ALLOWED_FILES
// (bin/core/src/ts_client.rs).
//
// No `@/` imports: `node --test fix_public_client.test.mjs` loads this
// file directly.

/** The client's own modules: code and declarations. */
export const CLIENT_MODULES = ["lib", "responses", "types", "terminal"];

/** mogh_auth_client's modules: only their declarations are loaded. */
export const AUTH_CLIENT_MODULES = [
  "lib",
  "passkey",
  "request",
  "responses",
  "signature",
  "tokens",
  "types",
];

/** The files under `/client` the Action editor loads. */
export function editorClientFiles(): string[] {
  return [
    ...CLIENT_MODULES.flatMap((module) => [`${module}.js`, `${module}.d.ts`]),
    ...AUTH_CLIENT_MODULES.map((module) => `mogh_auth_client.${module}.d.ts`),
  ];
}
