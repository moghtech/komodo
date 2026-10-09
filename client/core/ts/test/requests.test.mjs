// Run with `npm test` (builds first): the tests use the built client.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { KomodoClient } from "../dist/lib.js";

/** A local http server answering with `handle`, and its url. */
async function server(handle) {
  const requests = [];
  const http = createServer((req, res) => {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      requests.push({ url: req.url, headers: req.headers, body });
      handle(req, res);
    });
  });
  await new Promise((resolve) => http.listen(0, "127.0.0.1", resolve));
  const { port } = http.address();
  return { url: `http://127.0.0.1:${port}`, requests, http };
}

const apiKey = (url) =>
  KomodoClient(url, {
    type: "api-key",
    params: { key: "K-key", secret: "S-secret" },
  });

/**
 * A request with an api key follows no redirect: the key would go
 * along to wherever it points (fetch outside a browser keeps every
 * header but `Authorization` on a redirect to another origin).
 */
test("api key requests follow no redirect", async () => {
  const target = await server((_req, res) => res.end("{}"));
  const komodo = await server((_req, res) => {
    res.writeHead(307, { location: `${target.url}/read/GetVersion` });
    res.end();
  });
  try {
    await assert.rejects(apiKey(komodo.url).core_version(), (e) => {
      assert.equal(e.status, 1);
      return true;
    });
    assert.equal(komodo.requests.length, 1);
    assert.equal(komodo.requests[0].headers["x-api-key"], "K-key");
    assert.equal(target.requests.length, 0);
  } finally {
    target.http.close();
    komodo.http.close();
  }
});

/**
 * Core's own error body is marked (`server`), a proxy's page isn't:
 * only Core's 401 / 403 say something about the credentials.
 */
test("core's errors are told from a proxy's", async () => {
  let answer;
  const komodo = await server((_req, res) => answer(res));
  try {
    answer = (res) => {
      res.writeHead(401, { "content-type": "application/json" });
      res.end(JSON.stringify({ error: "Invalid user credentials", trace: [] }));
    };
    await assert.rejects(apiKey(komodo.url).core_version(), (e) => {
      assert.equal(e.status, 401);
      assert.equal(e.server, true);
      assert.equal(e.result.error, "Invalid user credentials");
      return true;
    });
    answer = (res) => {
      res.writeHead(401, { "content-type": "text/html" });
      res.end("<html>Sign in to the gateway</html>");
    };
    await assert.rejects(apiKey(komodo.url).core_version(), (e) => {
      assert.equal(e.status, 401);
      assert.equal(e.server, undefined);
      return true;
    });
  } finally {
    komodo.http.close();
  }
});
