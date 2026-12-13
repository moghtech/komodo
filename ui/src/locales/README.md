# Komodo UI Locales

English (`en`) is the authoritative source of truth for all UI strings.
Any missing keys in another locale automatically fall back to `en` at runtime,
so feature changes never get blocked waiting for translations.

## Directory Layout

- `en/` — Source of truth, bundled into the main chunk for instant fallback.
- `zh-CN/` — Simplified Chinese translation, lazy-loaded on demand.
- `index.ts` — Namespace registry and dynamic locale loaders.
- `i18next.d.ts` — TypeScript `CustomTypeOptions` augmentation for compile-time key checking.
- `locales.test.mjs` — Validates JSON syntax, orphan keys, non-empty values, and `{{var}}` placeholder parity.

## Adding a New Language

1. Create `ui/src/locales/<bcp47>/` (e.g. `ja`, `de`, `fr`) and copy the JSON files from `en/` for the strings you want to translate.
2. Add the locale code and native display name to `SUPPORTED_LOCALES` and `LOCALE_LABELS` in [`ui/src/lib/i18n-core.ts`](../lib/i18n-core.ts), plus any normalization aliases in `normalizeLocale`.
3. Register its lazy loader in `LOADERS` inside [`ui/src/locales/index.ts`](./index.ts).
4. Run `node --test src/locales/locales.test.mjs` from `ui/`.

## Simplified Chinese DevOps Glossary (简体中文术语表)

| English | 简体中文 | Notes |
| :--- | :--- | :--- |
| Komodo Core / Periphery | Core / Periphery | Keep proper nouns |
| Dashboard | 仪表盘 | |
| Server | 服务器 | |
| Swarm | Swarm 集群 | |
| Stack | Stack 堆栈 | Keep `Stack` prefix for Docker Compose clarity |
| Deployment | 部署 | |
| Build | 构建 | |
| Builder | 构建器 | |
| Repo | 代码仓库 | |
| Procedure | 流程 | |
| Action | 脚本动作 | |
| Resource Sync | 资源同步 | |
| Alerter | 告警器 | |
| Container | 容器 | |
| Terminal | 终端 | |
| Schedule | 定时任务 | |
| Alert / Update | 告警 / 更新记录 | |
