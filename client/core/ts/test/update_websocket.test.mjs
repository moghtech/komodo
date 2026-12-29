// Run with `npm test` (builds first): the tests use the built client.
import { test } from "node:test";
import assert from "node:assert/strict";
import { CancelToken, KomodoClient, generateSigningKey } from "../dist/lib.js";

/** Node's own WebSocket, which the fakes below replace. */
const NodeWebSocket = globalThis.WebSocket;

/**
 * Stands in for the WebSocket: every socket answers the login with the
 * next of `replies` (the last one over and over), as Core answers a
 * login it refuses, and then closes.
 */
function fakeCore(replies) {
  const sockets = [];
  globalThis.WebSocket = class extends EventTarget {
    constructor(url) {
      super();
      this.url = url;
      this.reply = replies[Math.min(sockets.length, replies.length - 1)];
      sockets.push(this);
      setTimeout(() => this.dispatchEvent(new Event("open")), 0);
    }
    send(_login) {
      setTimeout(() => {
        this.dispatchEvent(new MessageEvent("message", { data: this.reply }));
        this.close();
      }, 0);
    }
    close() {
      if (this.closed) return;
      this.closed = true;
      setTimeout(() => this.dispatchEvent(new Event("close")), 0);
    }
  };
  return sockets;
}

const komodo_at = (url) =>
  KomodoClient(url, {
    type: "api-key",
    params: { key: "key", secret: "secret" },
  });

const komodo = () => komodo_at("http://komodo.test");

/** The subscription's end, or "still running" after `ms` (then cancelled). */
async function endWithin(subscribe, ms) {
  const cancel = new CancelToken();
  let timer;
  const end = await Promise.race([
    subscribe(cancel),
    new Promise((resolve) => {
      timer = setTimeout(() => resolve("still running"), ms);
    }),
  ]);
  clearTimeout(timer);
  cancel.cancel();
  return end;
}

for (const [reply, status] of [
  ["[401 Unauthorized]: Invalid user credentials", 401],
  ["[403 Forbidden]: ip not allowed", 403],
]) {
  test(`a refused login (${status}) is not retried`, async () => {
    const sockets = fakeCore([reply]);
    const invalid = [];
    const end = await endWithin(
      (cancel) =>
        komodo().subscribe_to_update_websocket({
          on_update: () => {},
          on_invalid_user: (message) => invalid.push(message),
          retry_timeout_ms: 10,
          cancel,
        }),
      5_000,
    );
    assert.deepEqual(end, { type: "Refused", status, message: reply });
    assert.equal(sockets.length, 1);
    assert.deepEqual(invalid, [reply]);
  });
}

test("a login refused for now is retried", async () => {
  const sockets = fakeCore(["[429 Too Many Requests]: Too many attempts"]);
  const cancel = new CancelToken();
  const subscription = komodo().subscribe_to_update_websocket({
    on_update: () => {},
    retry_timeout_ms: 10,
    cancel,
  });
  while (sockets.length < 2) {
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  cancel.cancel();
  assert.deepEqual(await subscription, { type: "Cancelled" });
});

/**
 * Stands in for a browser's WebSocket, whose second argument is the
 * protocols: the headers object of a signed upgrade isn't one, and the
 * constructor throws a SyntaxError. Returns the urls it was made for.
 */
function browserWebSocket() {
  const made = [];
  globalThis.WebSocket = class extends EventTarget {
    constructor(url, protocols) {
      super();
      made.push(url);
      for (const protocol of [protocols ?? []].flat()) {
        if (!/^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(String(protocol))) {
          throw new DOMException(
            `The subprotocol '${protocol}' is invalid.`,
            "SyntaxError",
          );
        }
      }
    }
  };
  return made;
}

/** `subscribe` with its rejection as `{ rejected }`, ended within a second. */
const settleWithin = (subscribe) =>
  endWithin(
    (cancel) => subscribe(cancel).catch((rejected) => ({ rejected })),
    1_000,
  );

const subscribeWith = (client) => (cancel) =>
  client.subscribe_to_update_websocket({
    on_update: () => {},
    retry_timeout_ms: 10,
    cancel,
  });

/**
 * What fails every try the same way ends the subscription at once with
 * a rejection, as the client's other calls fail, instead of being
 * retried (and logged) every `retry_timeout_ms` forever.
 */
test("a signing key which doesn't parse ends the subscription at once", async () => {
  const sockets = fakeCore(["LOGGED_IN"]);
  const end = await settleWithin(
    subscribeWith(
      KomodoClient("http://komodo.test", {
        type: "signing-key",
        params: { privateKey: "not a key, and longer than thirty-two bytes" },
      }),
    ),
  );
  // The RequestError the client's requests reject with: the reason,
  // never the key.
  assert.equal(end.rejected?.status, 1, String(end));
  assert.match(end.rejected.result.trace[0], /32 characters or less, or pkcs8/);
  assert.ok(!JSON.stringify(end.rejected.result).includes("thirty-two"));
  assert.equal(sockets.length, 0);
});

test("a signing key where the WebSocket can't send headers (a browser) ends at once", async () => {
  const made = browserWebSocket();
  const { privateKey } = await generateSigningKey();
  const end = await settleWithin(
    subscribeWith(
      KomodoClient("http://komodo.test", {
        type: "signing-key",
        params: { privateKey },
      }),
    ),
  );
  assert.ok(end.rejected instanceof Error, String(end));
  assert.match(
    end.rejected.message,
    /^subscribe_to_update_websocket signs the websocket upgrade, which needs a WebSocket sending the headers it is given/,
  );
  assert.equal(end.rejected.cause?.name, "SyntaxError");
  assert.deepEqual(made, ["ws://komodo.test/ws/update"]);
});

test("a url the WebSocket refuses ends the subscription at once", async () => {
  globalThis.WebSocket = NodeWebSocket;
  const end = await settleWithin(subscribeWith(komodo_at("komodo.test")));
  assert.equal(end.rejected?.name, "SyntaxError", String(end));
});

test("a trailing slash of the url is trimmed", async () => {
  const sockets = fakeCore(["[401 Unauthorized]: Invalid user credentials"]);
  await KomodoClient("http://komodo.test//", {
    type: "api-key",
    params: { key: "key", secret: "secret" },
  }).subscribe_to_update_websocket({ on_update: () => {} });
  assert.equal(sockets[0].url, "ws://komodo.test/ws/update");
});
