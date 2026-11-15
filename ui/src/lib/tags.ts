// The tag filter, remembered per browser as a list of tag ids. A tag
// deleted later (in Settings > Tags, by another admin, by a Resource
// Sync) left its id there, and Core answers every list query carrying
// an unknown tag with a 404: the filtered tables and the dashboard
// showed nothing, with no error.
//
// No `@/` imports: `node --test src/lib/tags.test.mjs` loads this file
// directly.

/**
 * The ids of the tag filter which still name a tag. Until the tags
 * load (`tags` undefined), the filter is taken as it is. The same
 * array comes back when nothing is dropped, so a query keyed by it
 * stays put.
 */
export function knownTagIds(
  filter: string[],
  tags: { _id?: { $oid: string } }[] | undefined,
): string[] {
  if (!tags) return filter;
  const known = new Set(tags.map((tag) => tag._id?.$oid));
  const kept = filter.filter((id) => known.has(id));
  return kept.length === filter.length ? filter : kept;
}
