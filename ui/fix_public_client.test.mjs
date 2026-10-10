// Run with: `npm test` (in `ui/`). The bundle tests need the client
// built and installed (`runfile gen-client` / `npm run build-client`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "fs";
import { tmpdir } from "os";
import path from "path";
import { pathToFileURL } from "url";
import {
  authClientModules,
  buildPublicClient,
  localizeMoghAuthClient,
  moghAuthClientVersion,
  relocateAuthClientImports,
  servedFiles,
} from "./fix_public_client.mjs";

/** A specifier of the package itself: bare or `npm:`, any version or subpath. */
const PACKAGE = /["'](npm:)?mogh_auth_client(["'/@])/;
/** Any `from` import or re-export: a bundle has none left. */
const IMPORT = /^\s*(import|export)\s[^;]*\sfrom\s/m;

test("declaration imports of the package point at the served copy", () => {
  assert.equal(
    localizeMoghAuthClient(
      'import { type RequestError } from "mogh_auth_client";\n' +
        'export * as MoghAuth from "mogh_auth_client";\n' +
        'login: <T extends import("mogh_auth_client/dist/types.js").LoginRequest["type"]>() => Promise<import("mogh_auth_client").LoginResponses>;\n' +
        "// see mogh_auth_client::api::manage, 'mogh_auth_client_other'\n",
    ),
    'import { type RequestError } from "./mogh_auth_client.lib.js";\n' +
      'export * as MoghAuth from "./mogh_auth_client.lib.js";\n' +
      'login: <T extends import("./mogh_auth_client.types.js").LoginRequest["type"]>() => Promise<import("./mogh_auth_client.lib.js").LoginResponses>;\n' +
      "// see mogh_auth_client::api::manage, 'mogh_auth_client_other'\n",
  );
  // What an older script wrote: `npm:` forms, pinned or not.
  assert.equal(
    localizeMoghAuthClient('from "npm:mogh_auth_client"'),
    'from "./mogh_auth_client.lib.js"',
  );
  assert.equal(
    localizeMoghAuthClient("from 'npm:mogh_auth_client@^7.0.1/dist/tokens.js'"),
    "from './mogh_auth_client.tokens.js'",
  );
  assert.throws(
    () => localizeMoghAuthClient('from "mogh_auth_client/package.json"'),
    /Can't serve/,
  );
});

test("the package's own declarations import the served names", () => {
  const modules = ["lib", "request", "types"];
  assert.equal(
    relocateAuthClientImports(
      'import { a } from "./types.js";\nexport * as Request from "./request.js";\n' +
        'import("./types.js").Foo;\nimport { b } from "./unrelated.js";\n',
      modules,
    ),
    'import { a } from "./mogh_auth_client.types.js";\nexport * as Request from "./mogh_auth_client.request.js";\n' +
      'import("./mogh_auth_client.types.js").Foo;\nimport { b } from "./unrelated.js";\n',
  );
});

test("the version and modules come from the installed package", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "komodo-client-"));
  assert.throws(() => moghAuthClientVersion(dir), /run npm install/);
  const pkg = path.join(dir, "node_modules/mogh_auth_client");
  mkdirSync(path.join(pkg, "dist"), { recursive: true });
  const installed = (version) =>
    writeFileSync(
      path.join(pkg, "package.json"),
      JSON.stringify({ name: "mogh_auth_client", version }),
    );
  installed("8.0.0");
  assert.equal(moghAuthClientVersion(dir), "8.0.0");
  installed("latest");
  assert.throws(() => moghAuthClientVersion(dir), /Unexpected/);
  // Modules: a .d.ts with a .js beside it; lib and types required.
  for (const f of ["lib.d.ts", "lib.js", "types.d.ts", "tokens.d.ts"]) {
    writeFileSync(path.join(pkg, "dist", f), "");
  }
  assert.throws(() => authClientModules(dir), /no lib \/ types/);
  writeFileSync(path.join(pkg, "dist", "types.js"), "");
  assert.deepEqual(authClientModules(dir), ["lib", "types"]);
  assert.deepEqual(servedFiles(["lib", "types"]), [
    "lib.js",
    "lib.d.ts",
    "terminal.js",
    "terminal.d.ts",
    "types.js",
    "types.d.ts",
    "responses.js",
    "responses.d.ts",
    "mogh_auth_client.lib.js",
    "mogh_auth_client.lib.d.ts",
    "mogh_auth_client.types.js",
    "mogh_auth_client.types.d.ts",
  ]);
  // This repo's client (linked to the lib, or a registry release).
  assert.match(moghAuthClientVersion(), /^\d+\.\d+\.\d+/);
  assert.ok(authClientModules().includes("lib"));
});

test("the build has no package reference left, in code or declarations", async () => {
  const { version, modules, files } = await buildPublicClient();
  assert.deepEqual([...files.keys()].sort(), servedFiles(modules).sort());
  for (const [file, contents] of files) {
    assert.doesNotMatch(contents, PACKAGE, file);
    if (file.endsWith(".js")) {
      // Self-contained: nothing to fetch.
      assert.doesNotMatch(contents, IMPORT, file);
      assert.match(
        contents,
        new RegExp(`mogh_auth_client ${version.replace(/\./g, "\\.")} bundled`),
        file,
      );
    } else {
      // Declarations import only files served beside them.
      for (const [, spec] of contents.matchAll(/from\s+["']([^"']+)["']/g)) {
        assert.match(spec, /^\.\/[\w.-]+\.js$/, `${file}: ${spec}`);
        assert.ok(files.has(spec.slice(2)), `${file}: ${spec} is served`);
      }
    }
  }
  const lib = files.get("lib.js");
  assert.match(lib, /KomodoClient/);
  assert.match(lib, /\bMoghAuth\b/);
  // The auth client's own code is in there.
  assert.match(lib, /Reauthentication required/);
  assert.match(files.get("lib.d.ts"), /from "\.\/mogh_auth_client\.lib\.js"/);
  assert.match(
    files.get("mogh_auth_client.lib.d.ts"),
    /from "\.\/mogh_auth_client\.types\.js"/,
  );
});

test("the served client is the bundle, and loads without a network", async () => {
  const served = (file) =>
    readFileSync(path.join("public/client", file), "utf8");
  for (const file of servedFiles(authClientModules())) {
    assert.doesNotMatch(served(file), PACKAGE, file);
  }
  const lib = await import(
    pathToFileURL(path.resolve("public/client/lib.js")).href
  );
  assert.equal(typeof lib.KomodoClient, "function");
  assert.equal(typeof lib.MoghAuth.MoghAuthClient, "function");
  assert.equal(typeof lib.Types, "object");
  assert.equal(typeof lib.KOMODO_EXIT_CODE, "string");
  const auth = await import(
    pathToFileURL(path.resolve("public/client/mogh_auth_client.lib.js")).href
  );
  assert.equal(typeof auth.fetchJson, "function");
});
