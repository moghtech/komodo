// Run with: `node --test src/locales/locales.test.mjs` (in `ui/`).
// Validates locale JSON files without TypeScript stripping so it runs on any
// supported Node version.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";

const LOCALES_DIR = import.meta.dirname;
const SOURCE_LOCALE = "en";

function readJson(filePath) {
  return JSON.parse(readFileSync(filePath, "utf8"));
}

function flattenEntries(obj, prefix = "") {
  const out = new Map();
  for (const [key, value] of Object.entries(obj)) {
    const fullKey = prefix ? `${prefix}.${key}` : key;
    if (value !== null && typeof value === "object" && !Array.isArray(value)) {
      for (const [k, v] of flattenEntries(value, fullKey)) {
        out.set(k, v);
      }
    } else {
      out.set(fullKey, value);
    }
  }
  return out;
}

function extractPlaceholders(text) {
  const names = new Set();
  for (const match of text.matchAll(/\{\{\s*([^{},]+?)(?:\s*,[^{}]*)?\}\}/g)) {
    const name = match[1]?.trim();
    if (name) names.add(name);
  }
  return [...names].sort();
}

const localeDirs = readdirSync(LOCALES_DIR, { withFileTypes: true })
  .filter((entry) => entry.isDirectory())
  .map((entry) => entry.name)
  .sort();

const sourceFiles = readdirSync(path.join(LOCALES_DIR, SOURCE_LOCALE))
  .filter((name) => name.endsWith(".json"))
  .sort();

test("source locale (en) JSON files are valid non-empty string dictionaries", () => {
  assert.ok(localeDirs.includes(SOURCE_LOCALE), "missing en locale directory");
  assert.ok(sourceFiles.length > 0, "missing en locale json files");

  for (const file of sourceFiles) {
    const data = readJson(path.join(LOCALES_DIR, SOURCE_LOCALE, file));
    const entries = flattenEntries(data);
    assert.ok(entries.size > 0, `${SOURCE_LOCALE}/${file} has no entries`);
    for (const [key, value] of entries) {
      assert.equal(
        typeof value,
        "string",
        `${SOURCE_LOCALE}/${file}:${key} must be a string`,
      );
      assert.ok(
        value.trim().length > 0,
        `${SOURCE_LOCALE}/${file}:${key} must be non-empty`,
      );
    }
  }
});

test("translated locales have valid JSON, no orphan keys, and matching placeholders", () => {
  for (const locale of localeDirs) {
    if (locale === SOURCE_LOCALE) continue;
    const files = readdirSync(path.join(LOCALES_DIR, locale))
      .filter((name) => name.endsWith(".json"))
      .sort();

    for (const file of files) {
      assert.ok(
        sourceFiles.includes(file),
        `${locale}/${file} has no matching file in ${SOURCE_LOCALE}/`,
      );
      const sourceMap = flattenEntries(
        readJson(path.join(LOCALES_DIR, SOURCE_LOCALE, file)),
      );
      const targetMap = flattenEntries(
        readJson(path.join(LOCALES_DIR, locale, file)),
      );

      for (const [key, value] of targetMap) {
        assert.ok(
          sourceMap.has(key),
          `Orphan key ${locale}/${file}:${key} does not exist in ${SOURCE_LOCALE}/${file}`,
        );
        assert.equal(
          typeof value,
          "string",
          `${locale}/${file}:${key} must be a string`,
        );
        assert.ok(
          value.trim().length > 0,
          `${locale}/${file}:${key} must be non-empty`,
        );
        assert.deepEqual(
          extractPlaceholders(value),
          extractPlaceholders(sourceMap.get(key)),
          `Placeholder mismatch in ${locale}/${file}:${key}`,
        );
      }
    }
  }
});

test("zh-CN covers 100% of source locale keys", () => {
  for (const file of sourceFiles) {
    const sourceMap = flattenEntries(
      readJson(path.join(LOCALES_DIR, SOURCE_LOCALE, file)),
    );
    const zhMap = flattenEntries(
      readJson(path.join(LOCALES_DIR, "zh-CN", file)),
    );
    const missing = [...sourceMap.keys()].filter((key) => !zhMap.has(key));
    assert.deepEqual(
      missing,
      [],
      `zh-CN/${file} is missing keys: ${missing.join(", ")}`,
    );
  }
});
