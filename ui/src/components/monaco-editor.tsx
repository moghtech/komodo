// eslint-disable-next-line no-restricted-imports -- the one place wrapping it
import { MonacoEditor as MoghMonacoEditor, MonacoEditorProps } from "mogh_ui";
import { useEffect } from "react";

let configured: Promise<void> | undefined;

/**
 * Configures Monaco for Komodo, once: the compose file schema (yaml),
 * and the client's and Deno's declaration files for the Action editor
 * (~1 MB, fetched from Core). It ran on every page load, the login page
 * included, downloading Monaco itself and the declarations for sessions
 * which never open an editor: now when the first editor mounts. A
 * failure is logged, not retried (the yaml setup must run once).
 */
function configureMonaco() {
  configured ??= import("@/monaco")
    .then(({ default: initMonaco }) => initMonaco())
    .catch((error) => console.error("Failed to configure the editor", error));
  return configured;
}

/** mogh_ui's MonacoEditor, with Monaco configured for Komodo. */
export function MonacoEditor(props: MonacoEditorProps) {
  useEffect(() => {
    void configureMonaco();
  }, []);
  return <MoghMonacoEditor {...props} />;
}
