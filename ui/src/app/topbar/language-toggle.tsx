import { setAppLocale } from "@/lib/i18n";
import {
  DEFAULT_LOCALE,
  LOCALE_LABELS,
  normalizeLocale,
  SUPPORTED_LOCALES,
} from "@/lib/i18n-core";
import { ICONS } from "@/lib/icons";
import { ActionIcon, Menu } from "@mantine/core";
import { useTranslation } from "react-i18next";

export default function LanguageToggle() {
  const { t, i18n } = useTranslation("nav");
  const currentLocale =
    normalizeLocale(i18n.resolvedLanguage ?? i18n.language) ?? DEFAULT_LOCALE;

  return (
    <Menu position="bottom-end" offset={12}>
      <Menu.Target>
        <ActionIcon
          size="xl"
          variant="subtle"
          c="inherit"
          aria-label={t("topbar.language")}
        >
          <ICONS.Language size="1.3rem" />
        </ActionIcon>
      </Menu.Target>
      <Menu.Dropdown>
        {SUPPORTED_LOCALES.map((locale) => (
          <Menu.Item
            key={locale}
            rightSection={
              currentLocale === locale ? <ICONS.Check size="0.95rem" /> : null
            }
            onClick={() => void setAppLocale(locale)}
          >
            {LOCALE_LABELS[locale]}
          </Menu.Item>
        ))}
      </Menu.Dropdown>
    </Menu>
  );
}
