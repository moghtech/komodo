import type { Locale } from "@/lib/i18n-core";
import enCommon from "./en/common.json";
import enNav from "./en/nav.json";
import enEnums from "./en/enums.json";
import enDashboard from "./en/dashboard.json";
import enAlerts from "./en/alerts.json";
import enUpdates from "./en/updates.json";
import enResources from "./en/resources.json";

export const NAMESPACES = [
  "common",
  "nav",
  "enums",
  "dashboard",
  "alerts",
  "updates",
  "resources",
] as const;
export type Namespace = (typeof NAMESPACES)[number];
export const DEFAULT_NS: Namespace = "common";

export const EN_RESOURCES = {
  common: enCommon,
  nav: enNav,
  enums: enEnums,
  dashboard: enDashboard,
  alerts: enAlerts,
  updates: enUpdates,
  resources: enResources,
} as const;

export type LocaleResources = {
  [K in Namespace]: Record<string, unknown>;
};

const LOADERS: Record<Exclude<Locale, "en">, () => Promise<LocaleResources>> = {
  "zh-CN": async () => {
    const [common, nav, enums, dashboard, alerts, updates, resources] =
      await Promise.all([
        import("./zh-CN/common.json"),
        import("./zh-CN/nav.json"),
        import("./zh-CN/enums.json"),
        import("./zh-CN/dashboard.json"),
        import("./zh-CN/alerts.json"),
        import("./zh-CN/updates.json"),
        import("./zh-CN/resources.json"),
      ]);
    return {
      common: common.default,
      nav: nav.default,
      enums: enums.default,
      dashboard: dashboard.default,
      alerts: alerts.default,
      updates: updates.default,
      resources: resources.default,
    };
  },
};

export async function loadLocaleResources(
  locale: Locale,
): Promise<LocaleResources> {
  if (locale === "en") {
    return EN_RESOURCES as unknown as LocaleResources;
  }
  return LOADERS[locale]();
}
