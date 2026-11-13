import { themes as prismThemes, type PrismTheme } from "prism-react-renderer";
import type { Config } from "@docusaurus/types";
import type * as Preset from "@docusaurus/preset-classic";

import dotenv from "dotenv";
dotenv.config();

/** A Prism theme on another background color. */
const onBackground = (
  theme: PrismTheme,
  backgroundColor: string,
): PrismTheme => ({
  ...theme,
  plain: { ...theme.plain, backgroundColor },
});

const config: Config = {
  title: "Komodo",
  tagline: "Build and deployment system",
  favicon: "img/favicon.ico",

  // Set the production url of your site here
  url: process.env.DOCSITE_URL || "https://komo.do",
  // Set the /<baseUrl>/ pathname under which your site is served
  // For GitHub pages deployment, it is often '/<projectName>/'
  baseUrl: process.env.DOCSITE_BASE_URL || "/",

  // GitHub pages deployment config.
  // If you aren't using GitHub pages, you don't need these.
  organizationName: "moghtech", // Usually your GitHub org/user name.
  projectName: "komodo", // Usually your repo name.
  trailingSlash: false,
  deploymentBranch: "gh-pages-docs",

  onBrokenLinks: "throw",
  onBrokenAnchors: "throw",

  markdown: {
    hooks: {
      onBrokenMarkdownLinks: "warn",
    },
  },

  // Even if you don't use internationalization, you can use this field to set
  // useful metadata like html lang. For example, if your site is Chinese, you
  // may want to replace "en" with "zh-Hans".
  i18n: {
    defaultLocale: "en",
    locales: ["en"],
  },

  presets: [
    [
      "classic",
      {
        docs: {
          sidebarPath: "./sidebars.ts",
          editUrl: "https://github.com/moghtech/komodo/tree/main/docsite",
        },
        blog: false,
        theme: {
          customCss: "./src/css/custom.css",
        },
      } satisfies Preset.Options,
    ],
  ],

  clientModules: ["./src/clientModules/themeBfcache.ts"],

  themes: [
    [
      "@easyops-cn/docusaurus-search-local",
      {
        hashed: true,
        indexBlog: false,
        searchBarShortcutHint: false,
      },
    ],
  ],

  themeConfig: {
    image: "img/monitor-lizard.png",
    colorMode: {
      respectPrefersColorScheme: true,
    },
    navbar: {
      title: "KOMODO",
      hideOnScroll: true,
      logo: {
        alt: "monitor lizard",
        src: "img/komodo-512x512.png",
        width: "32px",
      },
      items: [
        {
          // src/theme/NavbarItem/ComponentTypes.tsx
          type: "custom-supporterBadge",
          position: "left",
          label: "Mogh Technologies",
          logo: "img/komodo-512x512.png",
          href: "https://mogh.tech/supporter",
        },
        {
          type: "docSidebar",
          sidebarId: "docs",
          position: "left",
          label: "Docs",
        },
        {
          href: "https://opencollective.com/komodo",
          label: "Donate",
          position: "right",
        },
        {
          href: "https://docs.rs/komodo_client/latest/komodo_client",
          label: "Docs.rs",
          position: "right",
        },
        {
          href: "https://github.com/moghtech/komodo",
          label: "GitHub",
          position: "right",
        },
      ],
    },
    footer: {
      links: [
        {
          title: "Docs",
          items: [
            { label: "Getting Started", to: "/docs/intro" },
            { label: "Setup", to: "/docs/setup" },
            { label: "Resources", to: "/docs/resources" },
          ],
        },
        {
          title: "Ecosystem",
          items: [
            { label: "CLI", to: "/docs/ecosystem/cli" },
            { label: "API", to: "/docs/ecosystem/api" },
            { label: "Community", to: "/docs/ecosystem/community" },
          ],
        },
        {
          title: "Project",
          items: [
            { label: "GitHub", href: "https://github.com/moghtech/komodo" },
            { label: "Donate", href: "https://opencollective.com/komodo" },
            { label: "Demo", href: "https://demo.komo.do" },
          ],
        },
      ],
      copyright: "© 2026 Mogh Technologies Inc. Licensed under GPL-3.0",
    },
    prism: {
      // Code blocks sit on the site palette (src/css/custom.css): bg-alt
      // in light, panel in dark.
      theme: onBackground(prismThemes.oneLight, "#f5f7fa"),
      darkTheme: onBackground(prismThemes.oneDark, "#161a22"),
      additionalLanguages: [
        "bash",
        "yaml",
        "toml",
        "rust",
        "json",
        "nginx",
        "hcl",
      ],
    },
  } satisfies Preset.ThemeConfig,
};

export default config;
