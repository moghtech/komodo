import * as monaco from "monaco-editor";
import { configureMonacoYaml } from "monaco-yaml";

/**
 * Don't need to await to continue app render,
 * will apply in background when ready.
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
  const clientFiles = [
    ...["lib", "responses", "types", "terminal"].flatMap((file) => [
      `${file}.js`,
      `${file}.d.ts`,
    ]),
    ...["lib", "passkey", "request", "responses", "tokens", "types"].map(
      (module) => `mogh_auth_client.${module}.d.ts`,
    ),
  ];
  const promises: Promise<unknown>[] = clientFiles.map((file) =>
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
