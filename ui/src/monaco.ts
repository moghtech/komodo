import * as monaco from "monaco-editor";
import { configureMonacoYaml } from "monaco-yaml";
import { editorClientFiles } from "@/lib/client-files";

/**
 * Configures Monaco for Komodo. Run once, when the first editor mounts
 * (components/monaco-editor.tsx), not awaited by it: the editor shows
 * at once and gets the schema / declarations when they arrive.
 */
export default async function initMonaco() {
  configureMonacoYaml(monaco, {
    enableSchemaRequest: true,
    schemas: [
      {
        fileMatch: ["**/*compose.yml", "**/*compose.yaml"],
        uri: new URL(
          "/schema/compose-spec.json",
          window.location.href,
        ).toString(),
      },
    ],
  });

  // The client Core serves (ui/fix_public_client.mjs): its modules,
  // and mogh_auth_client's declarations beside them, which the client's
  // declarations import as `./mogh_auth_client.<module>.js`.
  const promises: Promise<unknown>[] = editorClientFiles().map((file) =>
    fetch(`/client/${file}`)
      .then((res) => res.text())
      .then((dts) =>
        monaco.typescript.typescriptDefaults.addExtraLib(
          dts,
          `file:///client/${file}`,
        ),
      ),
  );
  promises.push(
    Promise.all(
      ["index.d.ts", "deno.d.ts"].map((file) =>
        fetch(`/${file}`)
          .then((res) => res.text())
          .then((dts) =>
            monaco.typescript.typescriptDefaults.addExtraLib(
              dts,
              `file:///${file}`,
            ),
          ),
      ),
    ),
  );

  await Promise.all(promises);

  monaco.typescript.typescriptDefaults.setCompilerOptions({
    module: monaco.typescript.ModuleKind.ESNext,
    target: monaco.typescript.ScriptTarget.ESNext,
    allowNonTsExtensions: true,
    moduleResolution: monaco.typescript.ModuleResolutionKind.NodeJs,
    typeRoots: ["index.d.ts"],
    allowTopLevelAwait: true,
    moduleDetection: 1,
  } as monaco.typescript.CompilerOptions);

  monaco.typescript.typescriptDefaults.setDiagnosticsOptions({
    diagnosticCodesToIgnore: [
      // Allows top level await
      1375,
      // Allows top level return
      1108,
    ],
  });
}
