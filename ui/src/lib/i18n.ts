import i18next from "i18next";
import { initReactI18next } from "react-i18next";
import {
  DEFAULT_LOCALE,
  LOCALE_STORAGE_KEY,
  Locale,
  resolveInitialLocale,
} from "@/lib/i18n-core";
import {
  DEFAULT_NS,
  EN_RESOURCES,
  loadLocaleResources,
  NAMESPACES,
} from "@/locales";

const i18n = i18next.createInstance();

void i18n.use(initReactI18next).init({
  resources: {
    en: EN_RESOURCES,
  },
  lng: DEFAULT_LOCALE,
  fallbackLng: DEFAULT_LOCALE,
  defaultNS: DEFAULT_NS,
  ns: [...NAMESPACES],
  interpolation: {
    escapeValue: false,
  },
});

function readStoredLocale(): string | null {
  try {
    return localStorage.getItem(LOCALE_STORAGE_KEY);
  } catch {
    return null;
  }
}

function writeStoredLocale(locale: Locale) {
  try {
    localStorage.setItem(LOCALE_STORAGE_KEY, locale);
  } catch {
    // storage unavailable
  }
}

function setDocumentLang(locale: Locale) {
  if (typeof document !== "undefined") {
    document.documentElement.lang = locale;
  }
}

/**
 * Switches the active UI language, lazy-loading its locale namespaces
 * if needed, and persists the preference.
 */
export async function setAppLocale(locale: Locale): Promise<void> {
  if (locale !== DEFAULT_LOCALE && !i18n.hasResourceBundle(locale, DEFAULT_NS)) {
    const resources = await loadLocaleResources(locale);
    for (const ns of NAMESPACES) {
      i18n.addResourceBundle(locale, ns, resources[ns], true, true);
    }
  }
  await i18n.changeLanguage(locale);
  writeStoredLocale(locale);
  setDocumentLang(locale);
}

/**
 * Resolves the initial UI language from localStorage / navigator and
 * schedules lazy loading when a non-default locale is active.
 */
export function initI18n(): Locale {
  const browserLanguages =
    typeof navigator !== "undefined"
      ? navigator.languages ?? (navigator.language ? [navigator.language] : [])
      : [];
  const initial = resolveInitialLocale({
    stored: readStoredLocale(),
    browserLanguages,
  });
  setDocumentLang(initial);
  if (initial !== DEFAULT_LOCALE) {
    void setAppLocale(initial);
  }
  return initial;
}

export default i18n;
