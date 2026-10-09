import { ConfigFieldArgs } from "mogh_ui";

/**
 * The `webhook_secret` field of a config with webhooks (Action, Build,
 * Procedure, Repo, Stack, Sync): a `secret` field, which mogh_ui's
 * Config renders masked, with a toggle to show it, and keeps out of
 * its confirm dialog (it shows that the secret changes, never its
 * values).
 */
export const WEBHOOK_SECRET_FIELD: ConfigFieldArgs = {
  secret: true,
  description:
    "Provide a custom webhook secret for this resource, or use the global default.",
  placeholder: "Input custom secret",
};
