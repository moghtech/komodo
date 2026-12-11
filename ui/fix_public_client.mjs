// The TS client served by Core at /client is what an Action imports
// under Deno (`import { KomodoClient } from '[[ACTION_API_URL]]/client/lib.js'`).
// Its JS files are BUNDLED from client/core/ts/dist: mogh_auth_client
// (and its dependency jwt-decode) are compiled into lib.js / terminal.js,
// so an Action fetches no npm package at all. The client an Action
// runs is exactly the one built with this Core release: no `npm:`
// specifier that resolves to another version later, and no registry
// policy (eg. Deno's minimum dependency age, which refuses a version
// published less than a day ago) can stop a run after a release.
//
// The declarations are served without a package reference either:
// mogh_auth_client's own modules are bundled beside the client as
// `mogh_auth_client.<module>.js` + `.d.ts`, and every `mogh_auth_client`
// import in a `.d.ts` points at them (`./mogh_auth_client.lib.js`,
// `./mogh_auth_client.types.js`, ...), which TypeScript, `deno check`
// (through Core's X-TypeScript-Types header) and the Action editor
// resolve to the `.d.ts` next to them. Core serves exactly these names
// (bin/core/src/ts_client.rs ALLOWED_FILES) and the editor loads the
// declarations (ui/src/lib/client-files.ts). The three lists are kept
// aligned by tests: Core's against public/client (`cargo test`), the
// editor's and public/client itself against this build (`npm test`).
//
// Usage, in ui/ (`runfile gen-client` runs it after building the client):
//   node fix_public_client.mjs           rebuilds public/client
//   node fix_public_client.mjs --check   fails unless public/client is
//                                        what the current client builds to

import * as esbuild from "esbuild";
import { existsSync, readdirSync, readFileSync, writeFileSync } from "fs";
import path from "path";
import { fileURLToPath, pathToFileURL } from "url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const CLIENT_DIR = path.join(__dirname, "../client/core/ts");
const PUBLIC_CLIENT_DIR = path.join(__dirname, "public/client");

/** The client's own modules: each bundled into one self-contained file. */
export const CLIENT_MODULES = ["lib", "terminal", "types", "responses"];
/** The served name of a mogh_auth_client module: `mogh_auth_client.<module>`. */
export const AUTH_PREFIX = "mogh_auth_client.";

function authClientDist(clientDir) {
  return path.join(clientDir, "node_modules/mogh_auth_client/dist");
}

/**
 * The exact version of mogh_auth_client the client is built with: the
 * one installed in its node_modules (a registry release, or the lib's
 * package linked with `file:` before a release is published).
 */
export function moghAuthClientVersion(clientDir = CLIENT_DIR) {
  const installed = path.join(
    clientDir,
    "node_modules/mogh_auth_client/package.json",
  );
  if (!existsSync(installed)) {
    throw new Error(
      `mogh_auth_client isn't installed in ${clientDir}: run npm install there first`,
    );
  }
  const { version } = JSON.parse(readFileSync(installed, "utf8"));
  if (!/^\d+\.\d+\.\d+(-[\w.]+)?$/.test(version ?? "")) {
    throw new Error(`Unexpected mogh_auth_client version '${version}'`);
  }
  return version;
}

/**
 * The mogh_auth_client modules (its `dist/*.d.ts` with a `.js` beside
 * each), sorted: what is served as `mogh_auth_client.<module>`.
 */
export function authClientModules(clientDir = CLIENT_DIR) {
  const dist = authClientDist(clientDir);
  if (!existsSync(dist)) {
    throw new Error(
      `${dist} is missing: run npm install in ${clientDir} first`,
    );
  }
  const modules = readdirSync(dist)
    .filter((file) => file.endsWith(".d.ts"))
    .map((file) => file.slice(0, -".d.ts".length))
    .filter((module) => existsSync(path.join(dist, `${module}.js`)))
    .sort();
  if (!modules.includes("lib") || !modules.includes("types")) {
    throw new Error(
      `mogh_auth_client's dist has no lib / types module (found: ${modules.join(", ")})`,
    );
  }
  return modules;
}

/** Every file name public/client holds and Core serves, for `authModules`. */
export function servedFiles(authModules) {
  return [
    ...CLIENT_MODULES,
    ...authModules.map((module) => AUTH_PREFIX + module),
  ].flatMap((name) => [`${name}.js`, `${name}.d.ts`]);
}

// A quoted specifier of the package: bare or `npm:`, with or without a
// version, optionally with a `/dist/<module>.js` subpath.
const PACKAGE_SPECIFIER =
  /(["'])(?:npm:)?mogh_auth_client(?:@[^/"']+)?(\/[^"']*)?\1/g;

/**
 * Every `mogh_auth_client` specifier of a client declaration file
 * pointed at the served copy: the package root becomes
 * `./mogh_auth_client.lib.js`, `mogh_auth_client/dist/<module>.js`
 * becomes `./mogh_auth_client.<module>.js` (resolved to the `.d.ts`
 * beside it).
 */
export function localizeMoghAuthClient(contents) {
  return contents.replace(PACKAGE_SPECIFIER, (whole, quote, subpath) => {
    let module = "lib";
    if (subpath) {
      const match = /^\/dist\/([\w-]+)\.js$/.exec(subpath);
      if (!match) {
        throw new Error(`Can't serve the mogh_auth_client import ${whole}`);
      }
      module = match[1];
    }
    return `${quote}./${AUTH_PREFIX}${module}.js${quote}`;
  });
}

/**
 * The relative imports of a mogh_auth_client declaration file
 * (`./types.js`, ...) pointed at the served names
 * (`./mogh_auth_client.types.js`).
 */
export function relocateAuthClientImports(contents, modules) {
  return contents.replace(
    /(["'])\.\/([\w-]+)\.js\1/g,
    (whole, quote, module) =>
      modules.includes(module)
        ? `${quote}./${AUTH_PREFIX}${module}.js${quote}`
        : whole,
  );
}

/**
 * What public/client must hold for the client in `clientDir`: the
 * bundled JS files and the localized declaration files, by name.
 * Nothing is written.
 */
export async function buildPublicClient(clientDir = CLIENT_DIR) {
  const version = moghAuthClientVersion(clientDir);
  const modules = authClientModules(clientDir);
  const dist = path.join(clientDir, "dist");
  const authDist = authClientDist(clientDir);
  for (const module of CLIENT_MODULES) {
    for (const file of [`${module}.js`, `${module}.d.ts`]) {
      if (!existsSync(path.join(dist, file))) {
        throw new Error(
          `${path.join(dist, file)} is missing: run npm run build in ${clientDir} first`,
        );
      }
    }
  }
  const entryPoints = {};
  for (const module of CLIENT_MODULES) {
    entryPoints[module] = path.join(dist, `${module}.js`);
  }
  for (const module of modules) {
    entryPoints[AUTH_PREFIX + module] = path.join(authDist, `${module}.js`);
  }
  const result = await esbuild.build({
    absWorkingDir: clientDir,
    entryPoints,
    entryNames: "[name]",
    outdir: PUBLIC_CLIENT_DIR,
    write: false,
    bundle: true,
    // No code splitting: every file stands alone, since Core serves
    // these names only and an Action imports lib.js alone.
    splitting: false,
    format: "esm",
    platform: "browser",
    target: "es2022",
    legalComments: "none",
    logLevel: "silent",
    banner: {
      js:
        `// komodo_client with mogh_auth_client ${version} bundled in` +
        ` (the mogh_auth_client.* files are that package, served for the` +
        ` client's type declarations). Generated by ui/fix_public_client.mjs: do not edit.`,
    },
  });
  const files = new Map();
  for (const out of result.outputFiles) {
    files.set(path.basename(out.path), out.text);
  }
  for (const module of CLIENT_MODULES) {
    files.set(
      `${module}.d.ts`,
      localizeMoghAuthClient(
        readFileSync(path.join(dist, `${module}.d.ts`), "utf8"),
      ),
    );
  }
  for (const module of modules) {
    files.set(
      `${AUTH_PREFIX}${module}.d.ts`,
      relocateAuthClientImports(
        readFileSync(path.join(authDist, `${module}.d.ts`), "utf8"),
        modules,
      ),
    );
  }
  const expected = servedFiles(modules);
  const missing = expected.filter((file) => !files.has(file));
  if (missing.length || files.size !== expected.length) {
    throw new Error(
      `The build produced ${[...files.keys()].join(", ")}, expected ${expected.join(", ")}`,
    );
  }
  return { version, modules, files };
}

/** What public/client holds that Core could serve. */
function presentFiles(dir) {
  return readdirSync(dir).filter(
    (file) => file.endsWith(".js") || file.endsWith(".d.ts"),
  );
}

async function main() {
  const { version, files } = await buildPublicClient();
  if (process.argv.includes("--check")) {
    const stale = [...files].filter(([file, expected]) => {
      const served = path.join(PUBLIC_CLIENT_DIR, file);
      return !existsSync(served) || readFileSync(served, "utf8") !== expected;
    });
    const extra = presentFiles(PUBLIC_CLIENT_DIR).filter((f) => !files.has(f));
    if (stale.length || extra.length) {
      console.error(
        `public/client differs from the client built with mogh_auth_client ${version}:` +
          (stale.length ? ` stale ${stale.map(([f]) => f).join(", ")}.` : "") +
          (extra.length ? ` unexpected ${extra.join(", ")}.` : "") +
          " Run 'runfile gen-client'.",
      );
      process.exit(1);
    }
    console.log(
      `public/client is up to date (mogh_auth_client ${version} bundled, ${files.size} files)`,
    );
    return;
  }
  console.log(
    `Building public client (mogh_auth_client ${version} bundled)...`,
  );
  for (const [file, contents] of files) {
    writeFileSync(path.join(PUBLIC_CLIENT_DIR, file), contents);
  }
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  await main();
}
