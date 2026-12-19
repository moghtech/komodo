// Run with: `npm test` (in `ui/`), or `node --test src/lib/parse.test.mjs`.
// Plain JS: the UI typechecks without Node's types. Node strips the
// types of `parse.ts` itself.

import { test } from "node:test";
import assert from "node:assert/strict";
import { quote } from "shell-quote";
import {
  envToText,
  parseCommandArgs,
  parseKeyValue,
  textToEnv,
} from "./parse.ts";

const args = (command) => {
  const parsed = parseCommandArgs(command);
  assert.equal(parsed.error, undefined, `parse error for ${command}`);
  return parsed.args;
};

test("command: nothing is expanded, the arguments are what was typed", () => {
  assert.deepEqual(args(`sh -c "rm -rf $CACHE_DIR/*"`), [
    "sh",
    "-c",
    "rm -rf $CACHE_DIR/*",
  ]);
  assert.deepEqual(args(`sh -c "pg_dump $DATABASE_URL -f /backup/db.sql"`), [
    "sh",
    "-c",
    "pg_dump $DATABASE_URL -f /backup/db.sql",
  ]);
  assert.deepEqual(args(`sh -c "find $UPLOAD_DIR -mtime +30 -delete"`), [
    "sh",
    "-c",
    "find $UPLOAD_DIR -mtime +30 -delete",
  ]);
  assert.deepEqual(args("sh -c 'echo $HOME'"), ["sh", "-c", "echo $HOME"]);
  assert.deepEqual(args("echo $HOME ${USER} $(id) `id` ~/x"), [
    "echo",
    "$HOME",
    "${USER}",
    "$(id)",
    "`id`",
    "~/x",
  ]);
  // Globs as written
  assert.deepEqual(args("curl -fsS http://api:8080/jobs/run?name=nightly"), [
    "curl",
    "-fsS",
    "http://api:8080/jobs/run?name=nightly",
  ]);
  assert.deepEqual(args("rm -rf /cache/* /tmp/[ab]?.log {a,b}"), [
    "rm",
    "-rf",
    "/cache/*",
    "/tmp/[ab]?.log",
    "{a,b}",
  ]);
  // '#' isn't a comment
  assert.deepEqual(args("echo # not a comment"), [
    "echo",
    "#",
    "not",
    "a",
    "comment",
  ]);
  assert.deepEqual(args("curl http://host/#/path"), [
    "curl",
    "http://host/#/path",
  ]);
  // Operators are plain arguments, no shell runs them
  assert.deepEqual(args("a|b c && d; e > f"), [
    "a|b",
    "c",
    "&&",
    "d;",
    "e",
    ">",
    "f",
  ]);
});

test("command: quoting and escapes", () => {
  assert.deepEqual(args(`"a b" 'c d' e\\ f`), ["a b", "c d", "e f"]);
  assert.deepEqual(args(`a"b"'c'd`), ["abcd"]);
  assert.deepEqual(args(`'' "" x`), ["", "", "x"]);
  assert.deepEqual(args(`"a\\"b\\\\c\\$d\\\`e\\x"`), ['a"b\\c$d`e\\x']);
  assert.deepEqual(args(`'a\\"b\\\\c'`), ['a\\"b\\\\c']);
  assert.deepEqual(args(`it\\'s`), ["it's"]);
  assert.deepEqual(args(`"it's"`), ["it's"]);
  assert.deepEqual(args(`'say "hi"'`), ['say "hi"']);
  assert.deepEqual(args("trailing\\"), ["trailing\\"]);
  assert.deepEqual(args("  spaced \t out\n lines  "), [
    "spaced",
    "out",
    "lines",
  ]);
  assert.deepEqual(args("joined\\\nline next"), ["joinedline", "next"]);
  assert.deepEqual(args(`"multi\nline" 'kept\nas is'`), [
    "multi\nline",
    "kept\nas is",
  ]);
  assert.deepEqual(args(""), []);
  assert.deepEqual(args("   "), []);
});

test("command: unclosed quotes are errors", () => {
  assert.match(parseCommandArgs(`sh -c "echo hi`).error ?? "", /double/);
  assert.match(parseCommandArgs(`echo 'hi`).error ?? "", /single/);
  assert.match(parseCommandArgs(`"a\\"`).error ?? "", /double/);
});

test("command: a saved command shows (shell-quote's quote) and parses back unchanged", () => {
  const cases = [
    ["sh", "-c", "rm -rf $CACHE_DIR/*"],
    ["curl", "-fsS", "http://api:8080/jobs/run?name=nightly"],
    ["echo", ""],
    ["echo", "it's!"],
    ["echo", "it's"],
    ["echo", 'say "hi"'],
    ["echo", `both ' and "`],
    ["echo", "back\\slash", "\\"],
    ["echo", "`cmd` $(cmd) ${VAR} $VAR"],
    ["echo", "#", "#tag", "a#b"],
    ["echo", "|", "&&", ";", ">", "<", "(", ")", "&"],
    ["echo", "*", "?", "[a]", "{a,b}", "~", "~/x", "!"],
    ["C:\\path\\to", "C:*", "C:"],
    ["multi\nline", "tab\there", "cr\rhere", "nbsp\u00a0here"],
    ["unicode ✓", "emoji 🦎", "ünï"],
    ["a'b\"c", "'", '"', "''", '""'],
    ["--opt=value with spaces", "-e", "KEY=VAL"],
    ["$'ansi'", "\\$", "\\'", '\\"'],
    ["line\u2028sep"],
  ];
  for (const argv of cases) {
    assert.deepEqual(args(quote(argv)), argv, `round trip of ${quote(argv)}`);
  }

  // And a deterministic fuzz over the characters that matter.
  const chars = ` \t\n'"\\$\`!#*?[]{}()|&;<>~=:,.-_/aZ0é`;
  let seed = 7;
  const random = () => {
    seed = (seed * 1103515245 + 12345) % 2 ** 31;
    return seed / 2 ** 31;
  };
  for (let n = 0; n < 2000; n++) {
    const argv = Array.from({ length: 1 + Math.floor(random() * 4) }, () =>
      Array.from(
        { length: Math.floor(random() * 8) },
        () => chars[Math.floor(random() * chars.length)],
      ).join(""),
    );
    assert.deepEqual(args(quote(argv)), argv, `round trip of ${quote(argv)}`);
  }
});

test("env: trimmed around '=', one pair of wrapping quotes removed", () => {
  assert.deepEqual(
    textToEnv(
      [
        "  # VARIABLE = value",
        "",
        "DEBUG = 1",
        'JSON={"a":1}',
        'GREETING="hello world"',
        "QUOTED='single'",
        "A=b=c",
        "URL=http://x/?a=1&b=2#frag",
        "EMPTY=",
        "NO_VALUE",
        "   ",
        "\t# tab comment",
        "WINDOWS=crlf\r",
      ].join("\n"),
    ),
    [
      { variable: "DEBUG", value: "1" },
      { variable: "JSON", value: '{"a":1}' },
      { variable: "GREETING", value: "hello world" },
      { variable: "QUOTED", value: "single" },
      { variable: "A", value: "b=c" },
      { variable: "URL", value: "http://x/?a=1&b=2#frag" },
      { variable: "EMPTY", value: "" },
      { variable: "NO_VALUE", value: "" },
      { variable: "WINDOWS", value: "crlf" },
    ],
  );
});

test("env: the shown `KEY=value` lines parse back to the same env", () => {
  const env = {
    JSON: '{"a":1}',
    QUOTED: '"x"',
    SINGLE: "'y'",
    SPACES: "  padded  ",
    INNER: 'say "hi" now',
    EQ: "a=b",
    URL: "postgres://u:p@db:5432/x?ssl=true",
    EMPTY: "",
  };
  const text = envToText(env);
  assert.deepEqual(
    Object.fromEntries(textToEnv(text).map((e) => [e.variable, e.value])),
    env,
  );
});

test("key value: the value keeps everything after the first '=' / ':'", () => {
  assert.deepEqual(
    parseKeyValue(
      [
        "SIGTERM: graceful (drains queue)",
        "SIGINT: fast shutdown",
        "SIGHUP=reload: config only",
        "SIGQUIT = quit now",
        "- SIGUSR1: user one",
        '"SIGUSR2: user two"',
        'SIGKILL: "quoted label"',
        "SIGALRM alarm label",
        "SIGNONE",
        "  # SIGTERM: comment",
        "// SIGINT: comment",
        "SIGCONT: continue # end of line comment",
      ].join("\n"),
    ),
    [
      { key: "SIGTERM", value: "graceful (drains queue)" },
      { key: "SIGINT", value: "fast shutdown" },
      { key: "SIGHUP", value: "reload: config only" },
      { key: "SIGQUIT", value: "quit now" },
      { key: "SIGUSR1", value: "user one" },
      { key: "SIGUSR2", value: "user two" },
      { key: "SIGKILL", value: "quoted label" },
      { key: "SIGALRM", value: "alarm label" },
      { key: "SIGNONE", value: "" },
      { key: "SIGCONT", value: "continue" },
    ],
  );
  // The Deployment config's default (all commented out).
  assert.deepEqual(
    parseKeyValue("  # SIGTERM: sigterm label\n  # SIGQUIT: sigquit label\n"),
    [],
  );
});
