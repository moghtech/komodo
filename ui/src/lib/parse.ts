// Parsers for text the user types into the UI. Kept free of imports
// (other than types), so `node --test src/lib/parse.test.mjs` runs them.

import type { Types } from "komodo_client";

/** Whitespace separating arguments outside of quotes. */
const ARG_SEPARATOR = /\s/;

/**
 * Splits a command into its arguments the way a POSIX shell does,
 * but without expanding anything: the arguments are what was typed.
 *
 * - Whitespace separates the arguments, unless quoted.
 * - `'...'` keeps everything up to the closing quote as is.
 * - `"..."` keeps everything up to the closing quote as is, except
 *   `\"`, `\\`, `\$` and `` \` ``, which stand for the character.
 * - Elsewhere `\x` stands for `x`, and a backslash before a newline
 *   joins the lines.
 *
 * `$VAR`, `*`, `?`, `~`, `#`, `|`, `;`, `&&`, `>` etc. are kept as
 * written, inside quotes or not: no shell runs the arguments, they go
 * to the container's command as they are (`sh -c '...'` runs a shell).
 *
 * This reverses `quote` from shell-quote, which the editor shows a
 * saved command with, so a saved command shows and saves unchanged.
 */
export function parseCommandArgs(
  command: string,
): { args: string[]; error?: undefined } | { args?: undefined; error: string } {
  const args: string[] = [];
  let current = "";
  // Whether an argument has started, which may be an empty quoted one.
  let started = false;
  let i = 0;
  while (i < command.length) {
    const c = command[i];
    if (ARG_SEPARATOR.test(c)) {
      if (started) {
        args.push(current);
        current = "";
        started = false;
      }
      i += 1;
    } else if (c === "'") {
      const end = command.indexOf("'", i + 1);
      if (end === -1) {
        return { error: "Missing the closing single quote (')" };
      }
      current += command.slice(i + 1, end);
      started = true;
      i = end + 1;
    } else if (c === '"') {
      i += 1;
      let closed = false;
      while (i < command.length) {
        const d = command[i];
        if (d === '"') {
          closed = true;
          i += 1;
          break;
        }
        if (d === "\\" && i + 1 < command.length) {
          const next = command[i + 1];
          if (next === '"' || next === "\\" || next === "$" || next === "`") {
            current += next;
            i += 2;
            continue;
          }
          if (next === "\n") {
            i += 2;
            continue;
          }
        }
        current += d;
        i += 1;
      }
      if (!closed) {
        return { error: 'Missing the closing double quote (")' };
      }
      started = true;
    } else if (c === "\\") {
      const next = command[i + 1];
      if (next === undefined) {
        // A trailing backslash, kept as typed.
        current += c;
        started = true;
        i += 1;
      } else if (next === "\n") {
        i += 2;
      } else {
        current += next;
        started = true;
        i += 2;
      }
    } else {
      current += c;
      started = true;
      i += 1;
    }
  }
  if (started) args.push(current);
  return { args };
}

/**
 * Parses `KEY=value` lines (eg. extra environment variables). Blank
 * lines and lines starting with `#` are skipped. The key and value are
 * trimmed, so `KEY = value` works, and the value is everything after
 * the first `=`. One pair of matching quotes around the whole value is
 * removed, like Core's `parse_key_value_list` does (`KEY="a b"` is
 * `a b`); quotes anywhere else are kept. A line without `=` is a key
 * with an empty value.
 */
export function textToEnv(env: string): Types.EnvironmentVar[] {
  return env
    .split("\n")
    .filter((line) => keepLine(line))
    .map((line) => {
      const at = line.indexOf("=");
      return at === -1
        ? { variable: line.trim(), value: "" }
        : {
            variable: line.slice(0, at).trim(),
            value: unwrapQuotes(line.slice(at + 1).trim()),
          };
    });
}

/**
 * Shows env as the `KEY=value` lines [textToEnv] parses back to the
 * same env. A value which parsing would change (surrounding spaces, or
 * wrapping quotes of its own) is shown in single quotes.
 */
export function envToText(env: Record<string, string>): string {
  return Object.entries(env)
    .map(([key, value]) =>
      value === value.trim() && unwrapQuotes(value) === value
        ? `${key}=${value}`
        : `${key}='${value}'`,
    )
    .join("\n");
}

/** Removes one pair of matching `"` or `'` around the whole value. */
function unwrapQuotes(value: string): string {
  if (value.length < 2) return value;
  const first = value[0];
  return (first === '"' || first === "'") && value.endsWith(first)
    ? value.slice(1, -1)
    : value;
}

function keepLine(line: string) {
  const trimmed = line.trim();
  return trimmed.length > 0 && !trimmed.startsWith("#");
}

/**
 * Parses a list of `KEY: value` / `KEY=value` pairs, like Core's
 * `parse_key_value_list` does (eg. the termination signal labels).
 * The key ends at the first `=` or `:`, without either at the
 * first space, and the value keeps the rest (spaces, further `:`).
 */
export function parseKeyValue(
  input: string,
): Array<{ key: string; value: string }> {
  const trimmed = input.trim();
  if (trimmed.length === 0) return [];
  return trimmed
    .split("\n")
    .map((line) => line.trim())
    .filter(
      (line) =>
        line.length > 0 && !line.startsWith("#") && !line.startsWith("//"),
    )
    .map((line) => {
      const no_comment = line.split(" #", 1)[0].trim();
      const no_dash = no_comment.startsWith("-")
        ? no_comment.slice(1).trim()
        : no_comment;
      const no_leading_quote = no_dash.startsWith('"')
        ? no_dash.slice(1)
        : no_dash;
      const no_trailing_quote = no_leading_quote.endsWith('"')
        ? no_leading_quote.slice(0, -1)
        : no_leading_quote;
      const separator = no_trailing_quote.search(/[=:]/);
      const at =
        separator === -1 ? no_trailing_quote.indexOf(" ") : separator;
      const [key, value] =
        at === -1
          ? [no_trailing_quote.trim(), ""]
          : [
              no_trailing_quote.slice(0, at).trim(),
              no_trailing_quote.slice(at + 1).trim(),
            ];
      const value_no_leading_quote = value.startsWith('"')
        ? value.slice(1)
        : value;
      const value_no_trailing_quote = value_no_leading_quote.endsWith('"')
        ? value_no_leading_quote.slice(0, -1)
        : value_no_leading_quote;
      return { key, value: value_no_trailing_quote.trim() };
    });
}
