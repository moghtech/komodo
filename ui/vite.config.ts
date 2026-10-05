import path from "path";
import dotenv from "dotenv";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

dotenv.config({ path: ".env.development" });

// The `YYYY-MM-DD` of this build, for the supporter badge: a key
// covers the releases published up to a date, compared against the
// build, never the clock. The release build sets KOMODO_RELEASE_DATE,
// else it is the day of the build.
const RELEASE_DATE =
  process.env.KOMODO_RELEASE_DATE ?? new Date().toISOString().slice(0, 10);

// https://vitejs.dev/config/
export default defineConfig({
  plugins: [react()],
  define: {
    __RELEASE_DATE__: JSON.stringify(RELEASE_DATE),
  },
  server: {
    allowedHosts: process.env.ALLOWED_HOSTS?.split(","),
  },
  resolve: {
    alias: [
      { find: "@", replacement: path.resolve(import.meta.dirname, "./src") },
      // monaco-editor >= 0.53 has an exports map ("./*.js": "./esm/vs/*.js"),
      // so legacy deep imports like "monaco-editor/esm/vs/..." no longer
      // resolve. monaco-worker-manager (used by monaco-yaml's worker) still
      // imports the legacy path — rewrite it to the exports-map form.
      {
        find: /^monaco-editor\/esm\/vs\/(.*)$/,
        replacement: "monaco-editor/$1",
      },
    ],
    // One copy of each package shared with mogh_ui and komodo_client,
    // also while they are linked (npm link / file:), whose own
    // node_modules would otherwise be used for their imports. This
    // matters most for mogh_auth_client: its `LOGIN_TOKENS` store keeps
    // this tab's current user in memory, so the app, komodo_client and
    // mogh_ui have to share the one instance.
    dedupe: [
      "@mantine/core",
      "@mantine/form",
      "@mantine/hooks",
      "@mantine/notifications",
      "@monaco-editor/react",
      "@tanstack/react-table",
      "@tanstack/react-query",
      "lucide-react",
      "mogh_auth_client",
      "monaco-editor",
      "monaco-yaml",
      "prettier",
      "react",
      "react-dom",
      "react-router-dom",
    ],
  },
  optimizeDeps: {
    // mogh_ui ships ESM source for a bundler (`.module.scss`, Monaco's
    // `?worker` imports, extensionless relative imports), which the dep
    // optimizer can't prebundle: Vite serves it as source.
    exclude: ["mogh_ui", "mogh_supporter"],
    // path-browserify is a CJS dep of monaco-yaml's yaml.worker. Vite's dep
    // scanner doesn't traverse `?worker` graphs, so without this it gets
    // served raw ("module is not defined" inside the worker). Force it
    // through prebundling to get CJS -> ESM interop.
    // @mantine/form and @tanstack/react-table are runtime-imported only via
    // the excluded mogh_ui — app src imports of react-table are
    // type-only, which the scanner erases — so they get served raw and their
    // nested CJS deps (fast-deep-equal, use-sync-external-store) break with
    // "does not provide an export named ...". Prebundling the packages
    // inlines those CJS deps with proper interop.
    include: ["path-browserify", "@mantine/form", "@tanstack/react-table"],
  },
  build: {
    // The only chunks above the default 500 kB warning limit are
    // monaco-editor's core (~2.7 MB) and prettier's typescript parser
    // (~900 kB). Both are already async — mogh_ui lazy-loads the editor
    // implementation, so they only download when an editor mounts — and
    // neither can be split further (each is one static import graph).
    // Raise the limit above them so the warning still catches an eager
    // chunk regression instead of firing on every build.
    chunkSizeWarningLimit: 2800,
    rolldownOptions: {
      output: {
        // Split stable vendor code out of the main chunk so app-code
        // changes don't invalidate the browser cache for react/mantine.
        codeSplitting: {
          groups: [
            {
              name: "react",
              test: /node_modules[\\/](react|react-dom|scheduler|react-router)[\\/]/,
            },
            {
              name: "mantine",
              test: /node_modules[\\/](@mantine|@floating-ui|react-transition-group|react-remove-scroll)[\\/]/,
            },
            {
              name: "tanstack",
              test: /node_modules[\\/]@tanstack[\\/]/,
            },
          ],
        },
      },
    },
  },
  css: {
    preprocessorOptions: {
      scss: {
        additionalData: '@use "mogh_ui/theme.scss" as theme;',
      },
    },
  },
});
