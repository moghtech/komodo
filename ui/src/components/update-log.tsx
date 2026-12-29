import { Code } from "@mantine/core";
import ErrorBoundary from "@/components/error-boundary";
import { updateLogToHtml } from "@/lib/log-html";

/**
 * An Update log (a stage's stdout / stderr) or a Core error, with
 * Core's markup and the ANSI colors ([updateLogToHtml]). In its own
 * error boundary: a log which fails to render shows the error in its
 * place, and the page (eg. the Action's editor) stays usable.
 */
export default function UpdateLog({ log }: { log: string }) {
  return (
    <ErrorBoundary label="this log">
      <Code
        component="pre"
        fz="sm"
        mah={500}
        dangerouslySetInnerHTML={{ __html: updateLogToHtml(log) }}
        style={{ overflowY: "auto", whiteSpace: "pre-wrap" }}
      />
    </ErrorBoundary>
  );
}
