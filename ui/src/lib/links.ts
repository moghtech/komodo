// Paths of the pages named by a container, service or terminal name.
// Names go into the path percent-encoded: a terminal named after its
// command (`/bin/zsh`) or holding `?` / `#` would otherwise match no
// route, or another terminal's. React Router decodes the params, the
// pages read the names as they are.
//
// No `@/` imports: `node --test src/lib/links.test.mjs` loads this
// file directly.

import type { Types } from "komodo_client";

const segment = encodeURIComponent;

export function containerLink(serverId: string, container: string) {
  return `/servers/${segment(serverId)}/container/${segment(container)}`;
}

export function stackServiceLink(stackId: string, service: string) {
  return `/stacks/${segment(stackId)}/service/${segment(service)}`;
}

export function terminalLink({
  target,
  name,
}: {
  target: Types.TerminalTarget;
  name: string;
}) {
  const terminal = `terminal/${segment(name)}`;
  switch (target.type) {
    case "Server":
      return `/servers/${segment(target.params.server ?? "")}/${terminal}`;
    case "Container":
      return `${containerLink(target.params.server, target.params.container)}/${terminal}`;
    case "Stack":
      return `${stackServiceLink(target.params.stack, target.params.service ?? "")}/${terminal}`;
    case "Deployment":
      return `/deployments/${segment(target.params.deployment)}/${terminal}`;
  }
}

/**
 * The name a new terminal gets by default: the command's program
 * (`zsh` for `/bin/zsh -l`), after the service, numbered past the
 * existing ones.
 */
export function nextTerminalName(
  command: string | undefined,
  service: string | undefined,
  existingTerminals: string[],
) {
  const program = !command
    ? "attach"
    : command.trim().split(" ")[0].split("/").pop() || "terminal";
  const base = `${service ? service + " " : ""}${program}`;
  for (let i = 1; i <= existingTerminals.length + 1; i++) {
    const name = i > 1 ? `${base} ${i}` : base;
    if (!existingTerminals.includes(name)) {
      return name;
    }
  }
  return base;
}
