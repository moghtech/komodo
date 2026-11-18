import { Code } from "@mantine/core";
import { useLayoutEffect, useRef } from "react";
import ErrorBoundary from "@/components/error-boundary";
import { updateLogToHtml } from "@/lib/log-html";

/**
 * An Update log (a stage's stdout / stderr) or a Core error, with
 * Core's markup and the ANSI colors ([updateLogToHtml]). In its own
 * error boundary: a log which fails to render shows the error in its
 * place, and the page (eg. the Action's editor) stays usable.
 *
 * With `follow` when first shown, keeps showing the end of the log as
 * it changes, until scrolled up.
 */
export default function UpdateLog({
  log,
  follow = false,
}: {
  log: string;
  follow?: boolean;
}) {
  const ref = useRef<HTMLPreElement>(null);
  // The scroll position of the end of the previous log
  const end = useRef(follow ? 0 : Infinity);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    // Allow being a few lines short of the end
    if (el.scrollTop >= end.current - 50) {
      el.scrollTo({ top: el.scrollHeight, behavior: "instant" });
    }
    end.current = el.scrollHeight - el.clientHeight;
  }, [log]);
  return (
    <ErrorBoundary label="this log">
      <Code
        ref={ref}
        component="pre"
        fz="sm"
        mah={500}
        dangerouslySetInnerHTML={{ __html: updateLogToHtml(log) }}
        style={{ overflowY: "auto", whiteSpace: "pre-wrap" }}
      />
    </ErrorBoundary>
  );
}
