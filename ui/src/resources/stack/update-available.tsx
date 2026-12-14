import {
  useExecute,
  useInvalidate,
  usePermissions,
  useRead,
  useWrite,
} from "@/lib/hooks";
import { notifications } from "@mantine/notifications";
import { Trans, useTranslation } from "react-i18next";
import { useStack } from ".";
import { Types } from "komodo_client";
import {
  ActionIcon,
  Box,
  Button,
  Group,
  HoverCard,
  Stack,
  Text,
} from "@mantine/core";
import { ICONS } from "@/lib/icons";
import ConfirmModalWithDisable from "@/components/confirm-modal-with-disable";
import { hexColorByIntention } from "mogh_ui";
import { updateRedeployServices } from "@/lib/stack-actions";

/** The Stack's list item info when it is up (an update can apply). */
function useUpStackInfo(id: string) {
  const stack = useStack(id);
  const state = stack?.info.state ?? Types.StackState.Unknown;
  return [Types.StackState.Down, Types.StackState.Unknown].includes(state)
    ? undefined
    : stack;
}

/**
 * The small "update available" badge of the Stacks table rows and the
 * dashboard cards: list item data only. (It was the header component
 * with `small`, which read the user's permission on the Stack first: a
 * GetPermission per row for a non admin, again on each window focus.)
 */
export function StackUpdateAvailableBadge({ id }: { id: string }) {
  const info = useUpStackInfo(id)?.info;
  if (!info?.services.some((s) => s.update_available)) return null;
  return <UpdateAvailableHoverCard services={info.services} small />;
}

/**
 * The header's "update available": the redeploy and "Check" for a user
 * who may execute the Stack, else the badge.
 */
export default function StackUpdateAvailable({ id }: { id: string }) {
  const { t } = useTranslation(["common", "resources"]);
  const { canExecute } = usePermissions({ type: "Stack", id });
  const { mutateAsync: deploy, isPending } = useExecute("DeployStack");
  const inv = useInvalidate();
  const { mutate: checkForUpdate, isPending: checkPending } = useWrite(
    "CheckStackForUpdate",
    {
      onSuccess: () => {
        notifications.show({
          message: t("resources:checkedForUpdates"),
          color: "blue",
        });
        inv(["ListStacks"]);
      },
    },
  );

  const deploying = useRead(
    "GetStackActionState",
    { stack: id },
    { refetchInterval: 5_000, enabled: canExecute },
  ).data?.deploying;
  const pending = isPending || deploying;

  const stack = useUpStackInfo(id);
  const info = stack?.info;

  if (!stack || !info) {
    return null;
  }

  const servicesWithUpdate = info.services.filter((s) => s.update_available);

  const updateAvailable = servicesWithUpdate.length > 0;

  // No quick deploy action / check for update button
  if (!canExecute) {
    return updateAvailable ? (
      <UpdateAvailableHoverCard services={info.services} />
    ) : null;
  }

  return (
    <>
      {updateAvailable && (
        <Box>
          <ConfirmModalWithDisable
            title={
              <Trans
                t={t}
                i18nKey="common:confirmRedeploy"
                components={{ b: <b /> }}
              />
            }
            confirmText={stack.name}
            icon={<ICONS.UpdateAvailable size="1rem" />}
            targetProps={{
              variant: "outline",
              bd: "1px solid var(--mantine-color-blue-7)",
            }}
            onConfirm={() =>
              deploy({ stack: id, services: updateRedeployServices(info) })
            }
            loading={pending}
            topAdditonal={
              (!info.auto_update_all_services || !!info.swarm_id) && (
                <Stack className="bordered-light" p="md" bdrs="md" gap="sm">
                  <Text size="lg">
                    {t("resources:servicesWithUpdate", {
                      count: servicesWithUpdate.length,
                    })}
                  </Text>
                  <Services services={info.services} />
                  {!!info.swarm_id && (
                    <Text c="dimmed">{t("resources:swarmRedeployNote")}</Text>
                  )}
                </Stack>
              )
            }
          >
            {t("resources:updateAvailable")}
          </ConfirmModalWithDisable>
        </Box>
      )}
      <Box>
        <Button
          title={t("resources:checkForUpdates")}
          variant="outline"
          c="dimmed"
          rightSection={<ICONS.UpdateAvailable size="1rem" />}
          onClick={() => checkForUpdate({ stack: id })}
          loading={checkPending}
        >
          {t("resources:check")}
        </Button>
      </Box>
    </>
  );
}

function UpdateAvailableHoverCard({
  services,
  small,
}: {
  services: Types.StackServiceWithUpdate[];
  small?: boolean;
}) {
  const updates = services.filter((s) => s.update_available).length;
  const { t } = useTranslation("resources");
  return (
    <Box>
      <HoverCard>
        <HoverCard.Target>
          {small ? (
            <ActionIcon
              variant="outline"
              bd={"1px solid " + hexColorByIntention("Neutral")}
              size="md"
              aria-label={t("updateAvailable")}
            >
              <ICONS.UpdateAvailable size="1rem" />
            </ActionIcon>
          ) : (
            <Button
              variant="outline"
              bd={"1px solid " + hexColorByIntention("Neutral")}
              leftSection={<ICONS.UpdateAvailable size="1rem" />}
            >
              {t("updatesAvailable", { count: updates })}
            </Button>
          )}
        </HoverCard.Target>
        <HoverCard.Dropdown>
          <Services services={services} />
        </HoverCard.Dropdown>
      </HoverCard>
    </Box>
  );
}

function Services({
  services,
}: {
  services: Types.StackServiceWithUpdate[] | undefined;
}) {
  return (
    <Stack gap="0">
      {services
        ?.filter((service) => service.update_available)
        ?.map((s) => (
          <Group key={s.service} gap="xs">
            <Text c="dimmed">{s.service}</Text>
            <Text c="dimmed"> - </Text>
            <Text>{s.latest_image || s.image}</Text>
          </Group>
        ))}
    </Stack>
  );
}
