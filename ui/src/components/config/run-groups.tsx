// The config groups an Action and a Procedure share: the schedule and
// the run webhook (each was written out in both configs).

import TimezoneSelector from "@/components/timezone-selector";
import CopyWebhookUrl from "@/components/webhook/copy-url";
import WebhookBuilder from "@/components/webhook/builder";
import { WEBHOOK_SECRET_FIELD } from "@/components/webhook/secret";
import { WebhookIntegration } from "@/lib/hooks";
import { renderOnlyFields } from "@/lib/utils";
import { WebhookIdOrName, webhookPath } from "@/lib/webhook";
import { Group, Select, Stack, TextInput } from "@mantine/core";
import { Types } from "komodo_client";
import {
  ConfigGroupArgs,
  ConfigItem,
  ConfigSwitch,
  LabelledSwitch,
} from "mogh_ui";

/** The schedule fields of an Action / Procedure config. */
interface ScheduleConfig {
  schedule_enabled?: boolean;
  schedule_format?: Types.ScheduleFormat;
  schedule?: string;
  schedule_timezone?: string;
  schedule_alert?: boolean;
}

export function scheduleGroup<T extends ScheduleConfig>({
  kind,
  config,
  update,
  disabled,
}: {
  kind: "Action" | "Procedure";
  config: T;
  update: Partial<T>;
  disabled: boolean;
}): ConfigGroupArgs<T> {
  const schedule = update.schedule ?? config.schedule;
  const cron = (update.schedule_format ?? config.schedule_format) === "Cron";
  return {
    label: "Schedule",
    description: `Configure the ${kind} to run at defined times using English or CRON.`,
    fields: {
      schedule_enabled: (
        schedule_enabled: boolean | undefined,
        set: (value: Partial<T>) => void,
      ) => (
        <ConfigSwitch
          label="Enabled"
          value={schedule ? !!schedule_enabled : false}
          disabled={disabled || !schedule}
          onCheckedChange={(schedule_enabled) =>
            set({ schedule_enabled } as Partial<T>)
          }
        />
      ),
      schedule_format: (
        schedule_format: Types.ScheduleFormat | undefined,
        set: (value: Partial<T>) => void,
      ) => (
        <ConfigItem
          label="Format"
          description="Choose whether to provide English or CRON schedule expression"
        >
          <Select
            value={schedule_format}
            onChange={(schedule_format) =>
              schedule_format &&
              set({
                schedule_format: schedule_format as Types.ScheduleFormat,
              } as Partial<T>)
            }
            data={Object.values(Types.ScheduleFormat)}
            w={{ base: "85%", lg: 400 }}
            disabled={disabled}
          />
        </ConfigItem>
      ),
      schedule: {
        label: "Expression",
        description: (
          <Stack gap="0" pt="0.2rem">
            {cron ? (
              <code>second - minute - hour - day - month - day-of-week</code>
            ) : (
              <>
                <code>- Run every day at 4:00 pm</code>
                <code>- Run at 21:00 on the 1st and 15th of the month</code>
                <code>- Every Sunday at midnight</code>
              </>
            )}
          </Stack>
        ),
        placeholder: cron ? "0 0 0 ? * SUN" : "Enter English expression",
      },
      schedule_timezone: (
        timezone: string | undefined,
        set: (value: Partial<T>) => void,
      ) => (
        <ConfigItem
          label="Timezone"
          description="Select specific IANA timezone for schedule expression."
        >
          <TimezoneSelector
            timezone={timezone ?? ""}
            onChange={(schedule_timezone) =>
              set({ schedule_timezone } as Partial<T>)
            }
            disabled={disabled}
          />
        </ConfigItem>
      ),
      schedule_alert: {
        description: "Send an alert when the scheduled run occurs",
      },
    } as ConfigGroupArgs<T>["fields"],
  };
}

/** The webhook fields of an Action / Procedure config. */
interface WebhookConfig {
  webhook_enabled?: boolean;
  webhook_secret?: string;
}

/**
 * The "Webhooks" group of an Action / Procedure: the url which runs it
 * on a push to `branch` (or any branch), built with [webhookPath].
 */
export function runWebhookGroup<T extends WebhookConfig>({
  resource,
  gitProvider,
  integration,
  branch,
  setBranch,
  target,
}: {
  resource: "action" | "procedure";
  /** The provider name the webhook builder remembers its choice under. */
  gitProvider: string;
  integration: WebhookIntegration;
  branch: string;
  setBranch: (branch: string) => void;
  target: { idOrName: WebhookIdOrName; id: string; name: string | undefined };
}): ConfigGroupArgs<T> {
  return {
    label: "Webhooks",
    description: `Copy the webhook given here, and configure your ${integration}-style repo provider to send webhooks to Komodo`,
    fields: {
      ...renderOnlyFields({
        Builder: () => (
          <WebhookBuilder
            gitProvider={gitProvider}
            extra={
              <Group align="end">
                <TextInput
                  label="Listen on branch?"
                  placeholder="Branch"
                  value={branch}
                  onChange={(e) => setBranch(e.target.value)}
                  w={{ base: "100%", sm: 200 }}
                  disabled={branch === "__ANY__"}
                />
                <LabelledSwitch
                  label="No branch check"
                  checked={branch === "__ANY__"}
                  onCheckedChange={(checked) =>
                    setBranch(checked ? "__ANY__" : "main")
                  }
                />
              </Group>
            }
          />
        ),
        run: () => (
          <CopyWebhookUrl
            label="Webhook URL - Run"
            integration={integration}
            path={webhookPath(resource, target, branch)}
          />
        ),
      }),
      webhook_enabled: true,
      webhook_secret: WEBHOOK_SECRET_FIELD,
    } as ConfigGroupArgs<T>["fields"],
  };
}
