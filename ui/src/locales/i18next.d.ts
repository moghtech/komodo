import type { DEFAULT_NS, EN_RESOURCES } from "./index";

declare module "i18next" {
  interface CustomTypeOptions {
    defaultNS: typeof DEFAULT_NS;
    resources: typeof EN_RESOURCES;
  }
}
