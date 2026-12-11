// What a Build's Info tab shows.
//
// No `@/` imports: `node --test src/lib/build-info.test.mjs` loads
// this file directly.

/**
 * The dockerfile of the Build's last successful build
 * (`info.built_contents`): "none" without it (not built since Core
 * records it, the repo moved on before Core read the file after the
 * build, or neither Write nor Inspect on the Build), "same" when it
 * is the file the tab shows above it (`info.remote_contents`, masked
 * alike for Inspect), else "shown".
 */
export function builtDockerfileView(
  built: string | undefined,
  latest: string | undefined,
): "none" | "same" | "shown" {
  if (!built) return "none";
  return built === latest ? "same" : "shown";
}
