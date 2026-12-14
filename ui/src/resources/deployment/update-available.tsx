import {
  useExecute,
  useInvalidate,
  usePermissions,
  useRead,
  useWrite,
} from "@/lib/hooks";
import { notifications } from "@mantine/notifications";
import { Trans, useTranslation } from "react-i18next";
import { useDeployment } from ".";
import { Types } from "komodo_client";
import { ActionIcon, Box, Button, HoverCard } from "@mantine/core";
import { ICONS } from "@/lib/icons";
import ConfirmModalWithDisable from "@/components/confirm-modal-with-disable";
import { hexColorByIntention } from "mogh_ui";

/**
 * The Deployment's list item when an update can apply to it: deployed
 * (its state known) and not from a Build (a Build redeploys it).
 */
function useUpdatableDeployment(id: string) {
  const deployment = useDeployment(id);
  const info = deployment?.info;
  const state = info?.state ?? Types.DeploymentState.Unknown;
  return !info ||
    info.build_id ||
    [Types.DeploymentState.NotDeployed, Types.DeploymentState.Unknown].includes(
      state,
    )
    ? undefined
    : deployment;
}

/**
 * The small "update available" badge of the Deployments table rows and
 * the dashboard cards: list item data only. (It was the header component
 * with `small`, which read the user's permission on the Deployment
 * first: a GetPermission per row for a non admin, again on each window
 * focus.)
 */
export function DeploymentUpdateAvailableBadge({ id }: { id: string }) {
  const info = useUpdatableDeployment(id)?.info;
  if (!info?.update_available) return null;
  return <UpdateAvailableHoverCard small />;
}

/**
 * The header's "update available": the redeploy and "Check" for a user
 * who may execute the Deployment, else the badge.
 */
export default function DeploymentUpdateAvailable({ id }: { id: string }) {
  const { t } = useTranslation(["common", "resources"]);
  const { canExecute } = usePermissions({ type: "Deployment", id });
  const { mutateAsync: deploy, isPending } = useExecute("Deploy");
  const inv = useInvalidate();
  const { mutate: checkForUpdate, isPending: checkPending } = useWrite(
    "CheckDeploymentForUpdate",
    {
      onSuccess: () => {
        notifications.show({
          message: t("resources:checkedForUpdates"),
          color: "blue",
        });
        inv(["ListDeployments"]);
      },
    },
  );

  const deploying = useRead(
    "GetDeploymentActionState",
    { deployment: id },
    { refetchInterval: 5_000, enabled: canExecute },
  ).data?.deploying;
  const pending = isPending || deploying;

  const deployment = useUpdatableDeployment(id);
  const info = deployment?.info;
  if (!deployment || !info) {
    return null;
  }

  if (!canExecute) {
    return info.update_available ? <UpdateAvailableHoverCard /> : null;
  }

  return (
    <>
      <Box>
        <Button
          title={t("resources:checkForUpdates")}
          variant="outline"
          c="dimmed"
          rightSection={<ICONS.UpdateAvailable size="1rem" />}
          onClick={() => checkForUpdate({ deployment: id })}
          loading={checkPending}
        >
          {t("resources:check")}
        </Button>
      </Box>
      {info?.update_available && (
        <Box>
          <ConfirmModalWithDisable
            title={
              <Trans
                t={t}
                i18nKey="common:confirmRedeploy"
                components={{ b: <b /> }}
              />
            }
            confirmText={deployment.name}
            icon={<ICONS.UpdateAvailable size="1rem" />}
            targetProps={{
              variant: "outline",
              bd: "1px solid var(--mantine-color-blue-7)",
            }}
            onConfirm={() =>
              deploy({
                deployment: id,
              })
            }
            loading={pending}
          >
            {t("resources:updateAvailable")}
          </ConfirmModalWithDisable>
        </Box>
      )}
    </>
  );
}

function UpdateAvailableHoverCard({ small }: { small?: boolean }) {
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
              {t("updateAvailable")}
            </Button>
          )}
        </HoverCard.Target>
        <HoverCard.Dropdown>{t("newerImageAvailable")}</HoverCard.Dropdown>
      </HoverCard>
    </Box>
  );
}
