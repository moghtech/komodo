// Swarm nodes as the UI names them.
//
// No `@/` imports: `node --test src/lib/swarm-nodes.test.mjs` loads
// this file directly.

interface NodeNames {
  ID?: string;
  Hostname?: string;
  Name?: string;
}

/** A node's key for selection and requests: its id, unique in the swarm. */
export function swarmNodeKey(node: NodeNames) {
  return node.ID ?? node.Hostname ?? node.Name ?? "Unknown";
}

/**
 * How the nodes of these ids are named for people: by hostname, with a
 * short id where the hostname isn't unique. A node which left and
 * rejoined stays listed (Down) under the same hostname, so a hostname
 * names two nodes, and Docker refuses it as ambiguous.
 */
export function swarmNodeLabels(nodes: NodeNames[], ids: string[]) {
  return ids.map((id) => {
    const node = nodes.find((node) => node.ID === id);
    const name = node?.Hostname ?? node?.Name;
    if (!name) return id;
    const shared =
      nodes.filter((other) => (other.Hostname ?? other.Name) === name).length >
      1;
    return shared ? `${name} (${id.slice(0, 12)})` : name;
  });
}
