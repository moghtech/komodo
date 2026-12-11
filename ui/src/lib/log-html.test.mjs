// Run with: `npm test` (in `ui/`).
// Plain JS: the UI typechecks without Node's types. Node strips the
// types of `log-html.ts` itself.

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  MAX_LOG_LINE_CHARS,
  ansiToHtmlOrEscaped,
  logLineToHtml,
  sanitizeOnlySpan,
  updateLogToHtml,
} from "./log-html.ts";

const XSS = '<img src=x onerror="alert(1)">';
const XSS_ESCAPED = "&lt;img src=x onerror=&quot;alert(1)&quot;&gt;";
// Long enough to overflow ansi-to-html's text regex (from about
// 3.36 million characters in V8): before the cap, the log viewer's
// fallback put this line into the page raw, and `updateLogToHtml`
// threw.
const HUGE = XSS + "a".repeat(3_500_000);

test("log line: a line too long to convert is cut and escaped", () => {
  const html = logLineToHtml(HUGE);
  assert.ok(!html.includes("<img"));
  assert.ok(html.startsWith(XSS_ESCAPED + "aaa"));
  assert.match(
    html,
    /line truncated: showing 65,536 of 3,500,030 characters\]<\/span>$/,
  );
  assert.ok(html.length < MAX_LOG_LINE_CHARS + 200);
});

test("log line: a conversion which throws shows the line escaped", () => {
  const html = ansiToHtmlOrEscaped(`${XSS}\x1b[31mred`, () => {
    throw new RangeError("Maximum call stack size exceeded");
  });
  assert.equal(html, `${XSS_ESCAPED}red`);
});

test("log line: ANSI colors convert, the text is escaped", () => {
  assert.equal(
    logLineToHtml("\x1b[31mred\x1b[0m <b>x</b>"),
    '<span style="color:#A00">red</span> &lt;b&gt;x&lt;/b&gt;',
  );
  assert.equal(logLineToHtml("a".repeat(MAX_LOG_LINE_CHARS)).length, 65_536);
});

test("log line: a cut never splits a surrogate pair", () => {
  const line = "a".repeat(MAX_LOG_LINE_CHARS - 1) + "😀" + "b".repeat(10);
  const html = logLineToHtml(line);
  assert.ok(html.startsWith("a".repeat(MAX_LOG_LINE_CHARS - 1) + "<span"));
});

test("update log: a line too long to convert is cut, escaped, and doesn't throw", () => {
  const html = updateLogToHtml(`first line\n${HUGE}\nlast line`);
  assert.ok(!html.includes("<img"));
  // sanitize-html leaves the quotes of text as they are.
  assert.ok(
    html.startsWith('first line\n&lt;img src=x onerror="alert(1)"&gt;aaa'),
  );
  assert.match(html, /line truncated: showing 65,536 of 3,500,030 characters/);
  assert.ok(html.endsWith("</span>\nlast line"));
});

test("update log: Core's spans and the ANSI colors are kept", () => {
  // lib/formatting `colored`, `muted`, `bold`
  const core =
    '<span style="color: var(--mantine-color-red-6)">ERROR</span>: ' +
    '<span style="color: var(--mantine-color-dimmed)">1</span> ' +
    '<span style="font-weight: bolder">x</span>';
  assert.equal(
    updateLogToHtml(core),
    '<span style="color:var(--mantine-color-red-6)">ERROR</span>: ' +
      '<span style="color:var(--mantine-color-dimmed)">1</span> ' +
      '<span style="font-weight:bolder">x</span>',
  );
  assert.equal(
    updateLogToHtml("\x1b[32mok\x1b[0m"),
    '<span style="color:#0A0">ok</span>',
  );
});

test("update log: other span styles are dropped (no overlay, no url fetch)", () => {
  assert.equal(
    sanitizeOnlySpan(
      '<span style="position:fixed;inset:0;z-index:99999;background:url(https://evil.example/x.png) center/cover">x</span>',
    ),
    "<span>x</span>",
  );
  assert.equal(
    sanitizeOnlySpan(
      '<span style="color: var(--mantine-color-red-6); position: fixed; background-image: url(https://evil.example/x.png)">x</span>',
    ),
    '<span style="color:var(--mantine-color-red-6)">x</span>',
  );
  assert.equal(
    sanitizeOnlySpan(
      '<span style="color: var(--mantine-color-red-6)) url(https://evil.example/x.png">x</span>',
    ),
    "<span>x</span>",
  );
  assert.equal(
    sanitizeOnlySpan(
      '<span style="font-size: 900px; font-weight: 700">x</span>',
    ),
    '<span style="font-weight:700">x</span>',
  );
});

test("update log: no markup but spans survives", () => {
  assert.equal(updateLogToHtml(XSS), "");
  assert.equal(updateLogToHtml("<script>alert(1)</script>ok"), "ok");
  assert.equal(updateLogToHtml('<a href="javascript:alert(1)">x</a>'), "x");
  assert.equal(
    updateLogToHtml('<span onclick="alert(1)" class="x">x</span>'),
    "<span>x</span>",
  );
  assert.equal(updateLogToHtml(""), "No log.");
});
