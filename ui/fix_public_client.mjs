// The TS client copied to public/client is served by Core at /client,
// and Actions import it under Deno (`--allow-all`). Its imports of
// mogh_auth_client become `npm:` specifiers pinned to the range the
// client is built against: a bare `npm:mogh_auth_client` resolves to
// the newest release on the registry whenever Deno fetches it (a fresh
// DENO_DIR, an Action with "reload deno deps"), which can be a major
// the client was never built for. Every specifier is pinned, the type
// imports (`import("mogh_auth_client/dist/types.js")`) included.
//
// Usage, in ui/ (`runfile gen-client` runs it after copying
// client/core/ts/dist to public/client):
//   node fix_public_client.mjs           rewrites public/client
//   node fix_public_client.mjs --check   fails unless public/client is
//                                        client/core/ts/dist rewritten

import { existsSync, readdirSync, readFileSync, writeFileSync } from "fs";
import path from "path";
import { fileURLToPath, pathToFileURL } from "url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const CLIENT_DIR = path.join(__dirname, "../client/core/ts");
const PUBLIC_CLIENT_DIR = path.join(__dirname, "public/client");

/**
 * The range of mogh_auth_client the TS client depends on. While the
 * dependency is a link (`file:`, before a release is published), the
 * linked package's own version, as `^<version>`.
 */
export function moghAuthClientRange(clientDir = CLIENT_DIR) {
  const manifest = JSON.parse(
    readFileSync(path.join(clientDir, "package.json"), "utf8"),
  );
  const spec = manifest.dependencies?.mogh_auth_client;
  if (!spec) {
    throw new Error(`${clientDir} doesn't depend on mogh_auth_client`);
  }
  if (/^[\^~]?\d+(\.\d+){0,2}$/.test(spec)) return spec;
  if (!/^(file:|link:|\.|\/)/.test(spec)) {
    throw new Error(`Can't pin mogh_auth_client '${spec}' for Deno`);
  }
  const installed = path.join(
    clientDir,
    "node_modules/mogh_auth_client/package.json",
  );
  if (!existsSync(installed)) {
    throw new Error(
      `mogh_auth_client is '${spec}': run npm install in ${clientDir} first`,
    );
  }
  return `^${JSON.parse(readFileSync(installed, "utf8")).version}`;
}

// A quoted `mogh_auth_client` specifier, bare or already `npm:` (with
// or without a version), with an optional subpath.
const SPECIFIER = /(["'])(?:npm:)?mogh_auth_client(?:@[^/"']+)?(\/[^"']*)?\1/g;

/** Every specifier of mogh_auth_client as `npm:mogh_auth_client@<range>`. */
export function pinMoghAuthClient(contents, range) {
  return contents.replace(
    SPECIFIER,
    (_, quote, subpath = "") =>
      `${quote}npm:mogh_auth_client@${range}${subpath}${quote}`,
  );
}

function clientFiles(dir) {
  return readdirSync(dir).filter(
    (file) => file.endsWith(".js") || file.endsWith(".d.ts"),
  );
}

function main() {
  const range = moghAuthClientRange();
  if (process.argv.includes("--check")) {
    const dist = path.join(CLIENT_DIR, "dist");
    const stale = clientFiles(dist).filter((file) => {
      const expected = pinMoghAuthClient(
        readFileSync(path.join(dist, file), "utf8"),
        range,
      );
      const served = path.join(PUBLIC_CLIENT_DIR, file);
      return !existsSync(served) || readFileSync(served, "utf8") !== expected;
    });
    if (stale.length) {
      console.error(
        `public/client differs from client/core/ts/dist with mogh_auth_client@${range}: ${stale.join(", ")}. Run 'runfile gen-client'.`,
      );
      process.exit(1);
    }
    console.log(`public/client is up to date (mogh_auth_client@${range})`);
    return;
  }
  console.log(`Fixing public client (mogh_auth_client@${range})...`);
  for (const file of clientFiles(PUBLIC_CLIENT_DIR)) {
    const file_path = path.join(PUBLIC_CLIENT_DIR, file);
    const contents = readFileSync(file_path, "utf8");
    const fixed = pinMoghAuthClient(contents, range);
    if (fixed !== contents) writeFileSync(file_path, fixed);
  }
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  main();
}
