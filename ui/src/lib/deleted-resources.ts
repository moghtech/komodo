// The names of the resources this tab deleted, by id. The Update of a
// delete comes in over the websocket when the resource is gone, so its
// toast couldn't look the name up any more and read "unknown".
//
// No `@/` imports: `node --test src/lib/deleted-resources.test.mjs`
// loads this file directly.

/** A toast shows for seconds: the last few deletes are enough. */
const KEPT = 100;

const names = new Map<string, string>();

/**
 * Remembers the resource a `Delete<Type>` write answered with (the one
 * it removed, as `Get<Type>` gave it).
 */
export function rememberDeletedResource(resource: unknown) {
  const { _id, name } = (resource ?? {}) as {
    _id?: { $oid?: string };
    name?: string;
  };
  const id = _id?.$oid;
  if (!id || !name) return;
  // Last in, the oldest go first.
  names.delete(id);
  names.set(id, name);
  for (const oldest of names.keys()) {
    if (names.size <= KEPT) break;
    names.delete(oldest);
  }
}

/** The name of a resource this tab deleted, by its id. */
export function deletedResourceName(id: string) {
  return names.get(id);
}
