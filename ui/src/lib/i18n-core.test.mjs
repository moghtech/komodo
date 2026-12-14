import { test } from "node:test";
import assert from "node:assert/strict";
import {
  DEFAULT_LOCALE,
  extractPlaceholders,
  normalizeLocale,
  resolveInitialLocale,
} from "./i18n-core.ts";

test("normalizeLocale maps supported and equivalent tags", () => {
  assert.equal(normalizeLocale("en"), "en");
  assert.equal(normalizeLocale("EN-US"), "en");
  assert.equal(normalizeLocale("en_GB"), "en");
  assert.equal(normalizeLocale("zh-CN"), "zh-CN");
  assert.equal(normalizeLocale("zh-cn"), "zh-CN");
  assert.equal(normalizeLocale("zh_CN"), "zh-CN");
  assert.equal(normalizeLocale("zh"), "zh-CN");
  assert.equal(normalizeLocale("zh-Hans"), "zh-CN");
  assert.equal(normalizeLocale("zh-Hans-CN"), "zh-CN");
  assert.equal(normalizeLocale("zh-SG"), "zh-CN");
});

test("normalizeLocale returns undefined for unsupported or empty tags", () => {
  assert.equal(normalizeLocale(undefined), undefined);
  assert.equal(normalizeLocale(null), undefined);
  assert.equal(normalizeLocale(""), undefined);
  assert.equal(normalizeLocale("   "), undefined);
  assert.equal(normalizeLocale("fr-FR"), undefined);
  assert.equal(normalizeLocale("zh-TW"), undefined);
});

test("resolveInitialLocale prefers stored over browserLanguages and falls back to en", () => {
  assert.equal(
    resolveInitialLocale({
      stored: "zh-CN",
      browserLanguages: ["en-US"],
    }),
    "zh-CN",
  );
  assert.equal(
    resolveInitialLocale({
      stored: "invalid",
      browserLanguages: ["fr-FR", "zh-Hans", "en-US"],
    }),
    "zh-CN",
  );
  assert.equal(
    resolveInitialLocale({
      stored: null,
      browserLanguages: ["ja-JP", "de-DE"],
    }),
    DEFAULT_LOCALE,
  );
  assert.equal(resolveInitialLocale({}), DEFAULT_LOCALE);
});

test("extractPlaceholders extracts sorted unique variable names", () => {
  assert.deepEqual(extractPlaceholders("Hello world"), []);
  assert.deepEqual(extractPlaceholders("Failed to show {{label}}"), ["label"]);
  assert.deepEqual(
    extractPlaceholders("{{ b }} then {{a, number}} and {{b}}"),
    ["a", "b"],
  );
});
