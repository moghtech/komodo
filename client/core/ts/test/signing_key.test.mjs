// Run with `npm test` (builds first): the tests use the built client.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash, createPublicKey, verify as nodeVerify } from "node:crypto";
import { createServer } from "node:http";
import {
  CancelToken,
  KomodoClient,
  MoghAuth,
  generateSigningKey,
  hybridPublicKey,
  postQuantumSignaturesSupported,
  signingKeys,
} from "../dist/lib.js";

const { privateKey, publicKey, postQuantumFingerprint } =
  await generateSigningKey();

/**
 * How the client signs here: with both keys (`hybrid`) where the
 * runtime's WebCrypto has ML-DSA-65, with the Ed25519 key alone
 * otherwise.
 */
const SCHEME = (await postQuantumSignaturesSupported()) ? "hybrid" : "ed25519";

/**
 * A local http server answering requests with `handle` and websocket
 * upgrades with `upgrade`, and its url. Every request is recorded with
 * whether its signature verifies as Core verifies one: over the host
 * the request names, its method, the path and query as received, its
 * timestamp, nonce and body, with the public key it names.
 */
async function server(handle, upgrade) {
  const requests = [];
  const upgrades = [];
  const sockets = [];
  const http = createServer((req, res) => {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", async () => {
      requests.push({
        at: Date.now(),
        url: req.url,
        method: req.method,
        headers: req.headers,
        body,
        verified: await verified(req, body),
        scheme: schemeOf(req),
      });
      handle(req, res);
    });
  });
  http.on("upgrade", async (req, socket) => {
    sockets.push(socket);
    const record = {
      at: Date.now(),
      url: req.url,
      headers: req.headers,
      verified: await verified(req, ""),
      scheme: schemeOf(req),
      frames: [],
    };
    upgrades.push(record);
    socket.on("data", (data) => {
      const opcode = data[0] & 0x0f;
      record.frames.push(opcode);
      // Answer the client's close with one of our own, so its socket
      // closes (the client waits for it), and let go of the socket.
      if (opcode === 8) socket.end(Buffer.from([0x88, 0x00]));
    });
    socket.on("error", () => {});
    upgrade(req, socket);
  });
  await new Promise((resolve) => http.listen(0, "127.0.0.1", resolve));
  const { port } = http.address();
  return {
    url: `http://127.0.0.1:${port}`,
    host: `127.0.0.1:${port}`,
    requests,
    upgrades,
    /** Closes the server, its kept alive connections and sockets included. */
    end: () => {
      for (const socket of sockets) socket.destroy();
      http.closeAllConnections();
      http.close();
    },
  };
}

/**
 * Whether the signature of a request verifies as Core verifies one,
 * with node:crypto rather than the client. With `X-API-PQ-PUBLIC-KEY`
 * (signed with both keys): the Ed25519 half and the ML-DSA-65 half of
 * the signature, both over the hybrid message, which names the public
 * key and the fingerprint of the ML-DSA-65 key. Without: the Ed25519
 * signature over the message of the Ed25519 key alone.
 */
async function verified(req, body) {
  const { headers } = req;
  if (!headers["x-api-signature"]) return false;
  const request = {
    host: headers["x-api-host"],
    method: req.method,
    pathAndQuery: req.url,
    timestamp: Number(headers["x-api-timestamp"]),
    nonce: headers["x-api-nonce"],
    body,
  };
  const publicKey = headers["x-api-public-key"];
  const signature = Buffer.from(headers["x-api-signature"], "base64");
  const postQuantum = headers["x-api-pq-public-key"];
  if (postQuantum === undefined) {
    return verifies(
      publicKey,
      await MoghAuth.signedMessage(request),
      signature,
    );
  }
  const message = await MoghAuth.hybridSignedMessage(
    request,
    publicKey,
    fingerprintOf(postQuantum),
  );
  return (
    signature.length === 64 + 3309 &&
    verifies(publicKey, message, signature.subarray(0, 64)) &&
    verifies(postQuantum, message, signature.subarray(64))
  );
}

/** Whether `signature` is `publicKey`'s (base64 spki) over `message`. */
function verifies(publicKey, message, signature) {
  const key = createPublicKey({
    key: Buffer.from(publicKey, "base64"),
    format: "der",
    type: "spki",
  });
  return nodeVerify(null, Buffer.from(message), key, signature);
}

/** The fingerprint of an ML-DSA-65 public key: base64 sha256 of its spki. */
function fingerprintOf(postQuantumPublicKey) {
  return createHash("sha256")
    .update(Buffer.from(postQuantumPublicKey, "base64"))
    .digest("base64");
}

/**
 * How a request was signed, as Core tells: `hybrid` when it carries
 * the ML-DSA-65 public key of the signing key (the fingerprint of the
 * key's own), `ed25519` otherwise.
 */
function schemeOf(req) {
  const postQuantum = req.headers["x-api-pq-public-key"];
  if (postQuantum === undefined) return "ed25519";
  return fingerprintOf(postQuantum) === postQuantumFingerprint
    ? "hybrid"
    : "another post-quantum key";
}

const json = (res, body, status = 200) => {
  res.writeHead(status, { "content-type": "application/json" });
  res.end(JSON.stringify(body));
};

/** Accepts a websocket upgrade and sends `LOGGED_IN`, as Core does for a signed one. */
function acceptUpgrade(req, socket) {
  const accept = createHash("sha1")
    .update(
      req.headers["sec-websocket-key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11",
    )
    .digest("base64");
  socket.write(
    [
      "HTTP/1.1 101 Switching Protocols",
      "Upgrade: websocket",
      "Connection: Upgrade",
      `Sec-WebSocket-Accept: ${accept}`,
      "",
      "",
    ].join("\r\n"),
  );
  const payload = Buffer.from("LOGGED_IN");
  socket.write(Buffer.concat([Buffer.from([0x81, payload.length]), payload]));
}

/**
 * Refuses a websocket upgrade before the switch, as Core refuses a
 * signed one: a complete answer, then the connection closes (a reset
 * mid answer would make the client's `WebSocket` try the upgrade again).
 */
function refuseUpgrade(status) {
  return (_req, socket) => {
    socket.end(
      `HTTP/1.1 ${status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n`,
    );
  };
}

const signingKey = (url) =>
  KomodoClient(url, { type: "signing-key", params: { privateKey } });

test("requests are signed as the user, the auth and terminal apis included", async () => {
  const komodo = await server((req, res) => {
    if (req.url === "/terminal/execute") {
      res.writeHead(200, { "content-type": "text/plain" });
      res.write("line 1\n");
      res.end("__KOMODO_EXIT_CODE:0\n");
      return;
    }
    json(res, req.url === "/user" ? { username: "u" } : { version: "2.4.0" });
  });
  try {
    const client = signingKey(komodo.url);
    assert.equal(await client.core_version(), "2.4.0");
    await client.write("UpdateBuild", { id: "b", config: {} });
    await client.execute("DeployStack", { stack: "s" });
    assert.deepEqual(await client.getUser(), { username: "u" });
    await client.auth.manage("GetUserId", {});
    const lines = [];
    let code;
    await client.execute_server_terminal(
      { server: "srv", command: "echo 1" },
      { onLine: (line) => lines.push(line), onFinish: (c) => (code = c) },
    );
    assert.deepEqual(lines, ["line 1"]);
    assert.equal(code, "0");

    assert.deepEqual(
      komodo.requests.map((r) => [r.method, r.url]),
      [
        ["POST", "/read/GetVersion"],
        ["POST", "/write/UpdateBuild"],
        ["POST", "/execute/DeployStack"],
        ["GET", "/user"],
        ["POST", "/auth/manage/GetUserId"],
        ["POST", "/terminal/execute"],
      ],
    );
    for (const request of komodo.requests) {
      assert.ok(request.verified, request.url);
      assert.equal(request.scheme, SCHEME, request.url);
      assert.equal(request.headers["x-api-host"], komodo.host);
      assert.equal(request.headers["x-api-public-key"], publicKey);
      assert.equal(request.headers["x-api-key"], undefined);
      assert.equal(request.headers.authorization, undefined);
      assert.equal(request.headers.cookie, undefined);
      assert.equal(request.headers["content-type"], "application/json");
    }
    assert.equal(
      komodo.requests[1].body,
      JSON.stringify({ id: "b", config: {} }),
    );
    assert.equal(komodo.requests[3].body, "");
  } finally {
    komodo.end();
  }
});

test("requests are signed with both keys where the runtime has ML-DSA-65", async () => {
  const keys = await signingKeys(privateKey);
  if (SCHEME === "ed25519") {
    // Signed with the Ed25519 key alone: the key has no ML-DSA-65 key
    // here, and so no form to register it enrolled.
    assert.equal(keys.postQuantum, undefined);
    assert.throws(() => hybridPublicKey(keys), /ML-DSA-65/);
    return;
  }
  // What Core takes to register the key enrolled.
  assert.equal(hybridPublicKey(keys), `${publicKey}.${postQuantumFingerprint}`);
  const komodo = await server((_req, res) => json(res, { version: "2.4.0" }));
  try {
    assert.equal(await signingKey(komodo.url).core_version(), "2.4.0");
    const signature = Object.entries(komodo.requests[0].headers).filter(
      ([name]) => name.startsWith("x-api-"),
    );
    assert.deepEqual(signature.map(([name]) => name).sort(), [
      "x-api-host",
      "x-api-nonce",
      "x-api-pq-public-key",
      "x-api-public-key",
      "x-api-signature",
      "x-api-timestamp",
    ]);
    // About 7 KB: `name: value\r\n` of the six.
    const size = signature.reduce(
      (total, [name, value]) => total + name.length + value.length + 4,
      0,
    );
    assert.ok(size > 7000 && size < 8000, `${size} bytes`);
  } finally {
    komodo.end();
  }
});

test("a request refused for its timestamp is sent once more, signed anew", async () => {
  let refusals = 0;
  const komodo = await server((req, res) => {
    if (req.method === "HEAD") return res.end();
    if (refusals++ === 0) {
      return json(
        res,
        { error: `${MoghAuth.SIGNED_AT_ANOTHER_TIME}: 1`, trace: [] },
        401,
      );
    }
    json(res, { version: "2.4.0" });
  });
  try {
    assert.equal(await signingKey(komodo.url).core_version(), "2.4.0");
    assert.deepEqual(
      komodo.requests.map((r) => r.method),
      ["POST", "HEAD", "POST"],
    );
    assert.notEqual(
      komodo.requests[2].headers["x-api-nonce"],
      komodo.requests[0].headers["x-api-nonce"],
    );
    assert.ok(komodo.requests[2].verified);
  } finally {
    komodo.end();
  }
});

test("signed requests follow no redirect, and errors pass through", async () => {
  const target = await server((_req, res) => json(res, { version: "x" }));
  const komodo = await server((_req, res) => {
    res.writeHead(307, { location: `${target.url}/read/GetVersion` });
    res.end();
  });
  try {
    await assert.rejects(signingKey(komodo.url).core_version(), (e) => {
      assert.equal(e.status, 1);
      return true;
    });
    assert.equal(target.requests.length, 0);
  } finally {
    target.end();
    komodo.end();
  }
  const refusing = await server((_req, res) =>
    json(res, { error: "Invalid user credentials", trace: [] }, 401),
  );
  try {
    await assert.rejects(signingKey(refusing.url).core_version(), (e) => {
      assert.equal(e.status, 401);
      assert.equal(e.server, true);
      return true;
    });
  } finally {
    refusing.end();
  }
});

test("a key which doesn't parse, or a bad address, is refused without a request", async () => {
  const komodo = await server((_req, res) => json(res, {}));
  try {
    const client = KomodoClient(komodo.url, {
      type: "signing-key",
      params: { privateKey: "not a key, and longer than thirty-two bytes" },
    });
    await assert.rejects(client.core_version(), (e) => {
      assert.equal(e.status, 1);
      assert.match(e.result.trace[0], /32 characters or less, or pkcs8/);
      assert.ok(!e.result.trace[0].includes("thirty-two"));
      return true;
    });
    await assert.rejects(
      client.auth.manage("GetUserId", {}),
      (e) => e.status === 1,
    );
    assert.equal(komodo.requests.length, 0);
  } finally {
    komodo.end();
  }
  assert.throws(
    () => signingKey("http://user:hunter2@komodo.test"),
    (e) => !e.message.includes("hunter2") && /credentials/.test(e.message),
  );
  assert.throws(() => signingKey("komodo.test"), /Invalid url/);
});

test("the update websocket logs in by its signed upgrade", async () => {
  const komodo = await server((_req, res) => json(res, {}), acceptUpgrade);
  try {
    const client = signingKey(komodo.url);
    const cancel = new CancelToken();
    let logins = 0;
    const subscription = client.subscribe_to_update_websocket({
      on_update: () => {},
      on_login: () => {
        logins += 1;
        cancel.cancel();
      },
      cancel,
    });
    assert.deepEqual(await subscription, { type: "Cancelled" });
    assert.equal(logins, 1);
    assert.equal(komodo.upgrades.length, 1);
    const [upgrade] = komodo.upgrades;
    assert.equal(upgrade.url, "/ws/update");
    assert.ok(upgrade.verified);
    assert.equal(upgrade.scheme, SCHEME);
    assert.equal(upgrade.headers["x-api-host"], komodo.host);
    // No login message: the first frame the client sent is its close.
    assert.deepEqual(upgrade.frames.slice(0, 1), [8]);
    assert.equal(komodo.requests.length, 0);
    assert.throws(
      () => client.get_update_websocket({ on_update: () => {} }),
      /subscribe_to_update_websocket/,
    );
    assert.throws(
      () =>
        client.connect_terminal({
          query: { target: { type: "Server", params: { server: "s" } } },
        }),
      /execute_terminal/,
    );
  } finally {
    komodo.end();
  }
});

test("a refused signed upgrade ends the subscription, told by a probe", async () => {
  const komodo = await server(
    (_req, res) =>
      json(res, { error: "Invalid user credentials", trace: [] }, 401),
    refuseUpgrade("401 Unauthorized"),
  );
  try {
    const invalid = [];
    const end = await signingKey(komodo.url).subscribe_to_update_websocket({
      on_update: () => {},
      on_invalid_user: (message) => invalid.push(message),
      retry_timeout_ms: 10,
    });
    assert.deepEqual(end, {
      type: "Refused",
      status: 401,
      message: "[401]: Invalid user credentials",
    });
    assert.deepEqual(invalid, ["[401]: Invalid user credentials"]);
    // One probe, and no upgrade after it: the subscription tried the
    // socket once. (Node's `WebSocket` itself tries a refused upgrade
    // twice, within milliseconds, before it reports the failure.)
    assert.deepEqual(
      komodo.requests.map((r) => r.url),
      ["/read/GetVersion"],
    );
    assert.ok(komodo.requests[0].verified);
    assert.ok(komodo.upgrades.length >= 1 && komodo.upgrades.length <= 2);
    for (const upgrade of komodo.upgrades) {
      assert.ok(upgrade.verified);
      assert.ok(upgrade.at <= komodo.requests[0].at);
    }
  } finally {
    komodo.end();
  }
});

test("an upgrade failing for another reason is retried", async () => {
  const komodo = await server(
    (_req, res) => json(res, { version: "2.4.0" }),
    refuseUpgrade("503 Service Unavailable"),
  );
  try {
    const cancel = new CancelToken();
    const subscription = signingKey(komodo.url).subscribe_to_update_websocket({
      on_update: () => {},
      retry_timeout_ms: 10,
      cancel,
    });
    while (komodo.upgrades.length < 2) {
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
    cancel.cancel();
    assert.deepEqual(await subscription, { type: "Cancelled" });
    assert.ok(komodo.requests.length >= 1);
    assert.ok(
      komodo.requests.every((r) => r.url === "/read/GetVersion" && r.verified),
    );
  } finally {
    komodo.end();
  }
});
