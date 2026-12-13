// Pure i18n locale resolution and placeholder utilities.
//
// No `@/` imports: `node --test src/lib/i18n-core.test.mjs` loads this
// file directly.

export const SUPPORTED_LOCALES = ["en", "zh-CN"] as const;

export type Locale = (typeof SUPPORTED_LOCALES)[number];

export const DEFAULT_LOCALE: Locale = "en";

export const LOCALE_STORAGE_KEY = "komodo-locale-v1";

export const LOCALE_LABELS: Record<Locale, string> = {
  en: "English",
  "zh-CN": "简体中文",
};

/**
 * Normalizes a BCP-47 locale tag to one of `SUPPORTED_LOCALES`, or
 * `undefined` if unsupported.
 */
export function normalizeLocale(
  input: string | null | undefined,
): Locale | undefined {
  if (!input) return undefined;
  const normalized = input.trim().replaceAll("_", "-").toLowerCase();
  if (!normalized) return undefined;

  for (const supported of SUPPORTED_LOCALES) {
    if (supported.toLowerCase() === normalized) {
      return supported;
    }
  }

  if (
    normalized === "zh" ||
    normalized === "zh-hans" ||
    normalized.startsWith("zh-hans-") ||
    normalized === "zh-sg"
  ) {
    return "zh-CN";
  }

  const [primary] = normalized.split("-");
  if (primary === "en") {
    return "en";
  }

  return undefined;
}

/**
 * Resolves the initial UI locale in priority order:
 * stored preference > browser languages > `DEFAULT_LOCALE`.
 */
export function resolveInitialLocale(options: {
  stored?: string | null;
  browserLanguages?: readonly string[];
}): Locale {
  const fromStored = normalizeLocale(options.stored);
  if (fromStored) return fromStored;

  for (const lang of options.browserLanguages ?? []) {
    const matched = normalizeLocale(lang);
    if (matched) return matched;
  }

  return DEFAULT_LOCALE;
}

/**
 * Extracts sorted unique interpolation variable names from `{{var}}`
 * or `{{var, format}}` placeholders in a translation string.
 */
export function extractPlaceholders(text: string): string[] {
  const names = new Set<string>();
  const pattern = /\{\{\s*([^{},]+?)(?:\s*,[^{}]*)?\}\}/g;
  for (const match of text.matchAll(pattern)) {
    const name = match[1]?.trim();
    if (name) names.add(name);
  }
  return [...names].sort();
}
