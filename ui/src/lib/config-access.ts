// Whether a resource's config page (or an Info tab's file editors) may
// be edited.
//
// Core masks a resource's config contents and secrets for a user
// without Write (environments, compose / sync files, dockerfiles,
// scripts: known secrets as `<NAME>`). A page opened without Write and
// granted it while open (its permission refetched: a window focus,
// another view of the resource mounting) turned editable on the config
// it had read without Write, until its Get refetched (every 30
// seconds): an edit of a masked text saved the placeholders as values.
// So a grant seen while the page is open asks the Get again, and the
// page stays read only until that answer arrived.
//
// No `@/` imports: `node --test src/lib/config-access.test.mjs` loads
// this file directly.

import type { Types } from "komodo_client";

type ResourceType = Exclude<Types.ResourceTarget["type"], "System">;

/** The Get of each resource type, and its id parameter. */
const RESOURCE_GETS = {
  Server: ["GetServer", "server"],
  Swarm: ["GetSwarm", "swarm"],
  Stack: ["GetStack", "stack"],
  Deployment: ["GetDeployment", "deployment"],
  Build: ["GetBuild", "build"],
  Repo: ["GetRepo", "repo"],
  Procedure: ["GetProcedure", "procedure"],
  Action: ["GetAction", "action"],
  Builder: ["GetBuilder", "builder"],
  Alerter: ["GetAlerter", "alerter"],
  ResourceSync: ["GetResourceSync", "sync"],
} as const satisfies Record<ResourceType, readonly [string, string]>;

/** The query key of a resource's Get, as `useRead` makes it. */
export function resourceGetKey(type: ResourceType, id: string) {
  const [request, param] = RESOURCE_GETS[type];
  return [request, { [param]: id }] as const;
}

/** What a page saw of the user's permission on its resource. */
export interface ConfigGrant {
  /** The level last seen, undefined until known. */
  level: string | undefined;
  /** Write was granted while the page was open. */
  granted: boolean;
  /** The Get's data update count when it was asked again for it. */
  askedAt?: number;
}

export const NO_GRANT: ConfigGrant = { level: undefined, granted: false };

/**
 * The state once the page sees `level` (undefined: not known yet,
 * nothing changes). Write after a known lower level is a grant; the
 * first level known (the page loading) is none: the Get and the
 * permission are read together then.
 */
export function seeLevel(
  state: ConfigGrant,
  level: string | undefined,
): ConfigGrant {
  if (level === undefined || level === state.level) return state;
  if (level !== "Write") return { level, granted: false };
  if (state.level === undefined) return { ...state, level };
  return { level, granted: true };
}

/**
 * The state once the Get was asked again for a grant, its data update
 * count `dataUpdateCount` then: any answer counted later was asked
 * after the grant (asking again cancels a request in flight).
 */
export function askedAgain(
  state: ConfigGrant,
  dataUpdateCount: number,
): ConfigGrant {
  if (!state.granted || state.askedAt !== undefined) return state;
  return { ...state, askedAt: dataUpdateCount };
}

/** Whether the Get must be asked again for a grant. */
export function mustAskAgain(state: ConfigGrant) {
  return state.granted && state.askedAt === undefined;
}

/**
 * Whether the page may be edited: with Write (`canWrite`, also off
 * with `ui_write_disabled`), on a config read with it: after a grant
 * seen while open, only once an answer of the Get asked again arrived.
 */
export function configEditable(
  canWrite: boolean,
  state: ConfigGrant,
  dataUpdateCount: number,
) {
  if (!canWrite) return false;
  if (!state.granted) return true;
  return state.askedAt !== undefined && dataUpdateCount > state.askedAt;
}
