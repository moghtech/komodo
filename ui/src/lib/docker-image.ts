// Docker image references as the UI shows them.
//
// No `@/` imports: `node --test src/lib/docker-image.test.mjs` loads
// this file directly.

/**
 * `image` without its `@digest` and, unless `withTag`, its `:tag`.
 * Only a `:` in the last path segment is a tag: `registry.local:5000/
 * app:1.2` is `registry.local:5000/app` (cutting at the first `:` made
 * it `registry.local`). A container of an untagged image reports the
 * image id (`sha256:...`): `configured` (the image the Deployment is
 * configured with) is shown then, else the short id.
 */
export function fmtDeploymentImage(
  image: string | undefined,
  configured: string | undefined,
  withTag = true,
): string | undefined {
  if (!image) return configured || undefined;
  if (image.startsWith("sha256:")) {
    return configured || image.slice(0, "sha256:".length + 12);
  }
  const noDigest = image.split("@")[0];
  if (withTag) return noDigest;
  const lastSlash = noDigest.lastIndexOf("/");
  const tagColon = noDigest.indexOf(":", lastSlash + 1);
  return tagColon === -1 ? noDigest : noDigest.slice(0, tagColon);
}
