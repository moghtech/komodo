// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { matchRoutes } from "react-router";
import {
  containerLink,
  nextTerminalName,
  stackServiceLink,
  terminalLink,
} from "./links.ts";

// The routes of the pages these paths lead to (router.tsx).
const ROUTES = [
  {
    path: "/:type",
    children: [
      { path: ":id/service/:service" },
      { path: ":id/container/:container" },
      { path: ":id/terminal/:terminal" },
      { path: ":id/service/:service/terminal/:terminal" },
      { path: ":id/container/:container/terminal/:terminal" },
    ],
  },
];

const paramsOf = (path) => matchRoutes(ROUTES, path)?.at(-1)?.params;

test("a terminal named after a path, or with ? / #, opens that terminal", () => {
  for (const name of ["/bin/zsh", "a?b", "a#b", "50% done", "zsh"]) {
    const server = terminalLink({
      target: { type: "Server", params: { server: "abc" } },
      name,
    });
    assert.deepEqual(paramsOf(server), {
      type: "servers",
      id: "abc",
      terminal: name,
    });
    const container = terminalLink({
      target: { type: "Container", params: { server: "abc", container: "db" } },
      name,
    });
    assert.deepEqual(paramsOf(container), {
      type: "servers",
      id: "abc",
      container: "db",
      terminal: name,
    });
    const service = terminalLink({
      target: { type: "Stack", params: { stack: "s1", service: "web" } },
      name,
    });
    assert.deepEqual(paramsOf(service), {
      type: "stacks",
      id: "s1",
      service: "web",
      terminal: name,
    });
    const deployment = terminalLink({
      target: { type: "Deployment", params: { deployment: "d1" } },
      name,
    });
    assert.deepEqual(paramsOf(deployment), {
      type: "deployments",
      id: "d1",
      terminal: name,
    });
  }
  // Unencoded, `/bin/zsh` matched no route and `a?b` opened `a`.
  assert.equal(paramsOf("/servers/abc/terminal//bin/zsh"), undefined);
});

test("container and service pages by name", () => {
  assert.deepEqual(paramsOf(containerLink("abc", "my.db-1")), {
    type: "servers",
    id: "abc",
    container: "my.db-1",
  });
  assert.deepEqual(paramsOf(stackServiceLink("s1", "a b")), {
    type: "stacks",
    id: "s1",
    service: "a b",
  });
});

test("new terminals are named after the program, not its path", () => {
  assert.equal(nextTerminalName("/bin/zsh -l", undefined, []), "zsh");
  assert.equal(nextTerminalName("bash", "web", ["web bash"]), "web bash 2");
  assert.equal(nextTerminalName(undefined, undefined, []), "attach");
  assert.equal(nextTerminalName("sh", undefined, ["sh", "sh 2"]), "sh 3");
});

test("route params arrive decoded: the pages must not decode again", () => {
  const swarmRoutes = [
    { path: "/:type", children: [{ path: ":id/swarm-config/:config" }] },
  ];
  const params = matchRoutes(
    swarmRoutes,
    `/swarms/s1/swarm-config/${encodeURIComponent("100% app")}`,
  )?.at(-1)?.params;
  assert.equal(params.config, "100% app");
  // What the swarm pages did on top: a URIError for any '%'.
  assert.throws(() => decodeURIComponent(params.config), URIError);
});
