// Logs from Core and from containers rendered as html: Core's own
// span markup (lib/formatting: `muted`, `bold`, `colored`) and the
// ANSI colors of command output. Every log here was written by
// something outside the UI (a build, an Action script, a container),
// so nothing in it may reach the page as markup but those spans.
//
// No `@/` imports: `node --test src/lib/log-html.test.mjs` loads
// this file directly.

import sanitizeHtml from "sanitize-html";
import ConvertAnsiToHtml from "ansi-to-html";

/**
 * The longest log line converted to html, in characters. ansi-to-html
 * matches a run of text with a regex whose backtracking stack grows
 * with the run, and throws "Maximum call stack size exceeded" from
 * about 3.3 million characters. A longer line is cut here, with a
 * marker saying how long it was: a line of this size can't be read in
 * the page anyway.
 */
export const MAX_LOG_LINE_CHARS = 64 * 1024;

/** Escapes text for use as html text or a quoted attribute value. */
export function escapeHtml(text: string) {
  return text.replace(/[&<>"']/g, (char) => HTML_ESCAPES[char]);
}

const HTML_ESCAPES: Record<string, string> = {
  "&": "&amp;",
  "<": "&lt;",
  ">": "&gt;",
  '"': "&quot;",
  "'": "&#39;",
};

/**
 * The span styles kept in a log. Core's markup uses only these
 * (`color: var(--mantine-color-*)`, `font-weight: bolder`). Anything
 * else (position, size, background, a url) would let the output of a
 * build or a script lay itself over the UI, or make the browser of
 * whoever opens the log fetch a url, so it is dropped. The ANSI colors
 * are added after sanitizing, so they don't need to be listed.
 */
const ALLOWED_SPAN_STYLES = {
  color: [
    /^var\(--mantine-color-[a-z0-9-]+\)$/,
    /^#[0-9a-f]{3,8}$/i,
    /^rgb\(\d{1,3}, ?\d{1,3}, ?\d{1,3}\)$/,
  ],
  "font-weight": [/^(bold|bolder|normal|[1-9]00)$/],
};

/** Keeps only `<span>`s with the allowed styles, all else is text. */
export function sanitizeOnlySpan(log: string) {
  return sanitizeHtml(log, {
    allowedTags: ["span"],
    allowedAttributes: { span: ["style"] },
    allowedStyles: { span: ALLOWED_SPAN_STYLES },
  });
}

/**
 * `convert(text)`, or the text escaped (its ANSI sequences removed)
 * when the conversion throws: a line is never put into the page as it
 * came, whatever the converter does with it.
 */
export function ansiToHtmlOrEscaped(
  text: string,
  convert: (text: string) => string,
) {
  try {
    return convert(text);
  } catch {
    return escapeHtml(stripAnsi(text));
  }
}

// eslint-disable-next-line no-control-regex -- an ANSI sequence starts with ESC
const ANSI_SEQUENCE = /\x1b\[[0-9;?]*[@-~]/g;

function stripAnsi(text: string) {
  return text.replace(ANSI_SEQUENCE, "");
}

/** The first [MAX_LOG_LINE_CHARS] of a longer line. */
function cutLine(line: string) {
  let end = MAX_LOG_LINE_CHARS;
  // Don't split a surrogate pair (an emoji, ...).
  const last = line.charCodeAt(end - 1);
  if (last >= 0xd800 && last <= 0xdbff) end -= 1;
  return line.slice(0, end);
}

/** Html said after a cut line. Only allowed span styles. */
function truncatedMarker(length: number) {
  return (
    '<span style="color: var(--mantine-color-dimmed)">' +
    ` … [line truncated: showing ${MAX_LOG_LINE_CHARS.toLocaleString("en-US")}` +
    ` of ${length.toLocaleString("en-US")} characters]</span>`
  );
}

const logViewerAnsi = new ConvertAnsiToHtml({
  fg: "#d4d4d4",
  bg: "#1e1e1e",
  newline: false,
  escapeXML: true,
  stream: false,
});

/**
 * One line of a container / service log as html: its text escaped,
 * its ANSI colors as spans. A line over [MAX_LOG_LINE_CHARS] is cut.
 */
export function logLineToHtml(line: string) {
  if (line.length <= MAX_LOG_LINE_CHARS) {
    return ansiToHtmlOrEscaped(line, (line) => logViewerAnsi.toHtml(line));
  }
  return (
    ansiToHtmlOrEscaped(cutLine(line), (line) => logViewerAnsi.toHtml(line)) +
    truncatedMarker(line.length)
  );
}

const updateLogAnsi = new ConvertAnsiToHtml();

/**
 * An Update log (or a Core error) as html: Core's spans kept
 * ([sanitizeOnlySpan]), then the ANSI colors as spans. A line over
 * [MAX_LOG_LINE_CHARS] is cut, and shown as plain text (cutting it
 * could split Core's markup).
 */
export function updateLogToHtml(log: string) {
  if (!log) return "No log.";
  const lines = log.split("\n");
  const capped = lines.some((line) => line.length > MAX_LOG_LINE_CHARS)
    ? lines
        .map((line) =>
          line.length > MAX_LOG_LINE_CHARS
            ? escapeHtml(cutLine(line)) + truncatedMarker(line.length)
            : line,
        )
        .join("\n")
    : log;
  const sanitized = sanitizeOnlySpan(capped);
  try {
    return updateLogAnsi.toHtml(sanitized);
  } catch {
    // Already safe html (sanitized): only the ANSI colors are lost.
    return stripAnsi(sanitized);
  }
}
