import { fmtDateWithMinutes, fmtDuration, fmtUpperCamelcase } from "mogh_ui";
import { useInvalidate, useRead, useUser, useWrite } from "@/lib/hooks";
import { ResourceComponents, UsableResource } from "@/resources";
import { ActionIcon, Button, Drawer, Group, Stack, Text } from "@mantine/core";
import ErrorBoundary from "@/components/error-boundary";
import { ICONS } from "@/lib/icons";
import { Clock, Link2 } from "lucide-react";
import { CopyButton } from "mogh_ui";
import { MonacoEditor } from "@/components/monaco-editor";
import { LoadingScreen } from "mogh_ui";
import { atom, useAtom } from "jotai";
import ResourceLink from "@/resources/link";
import { notifications } from "@mantine/notifications";
import { ConfirmButton } from "mogh_ui";
import { To, useLocation, useNavigate } from "react-router-dom";
import { useTranslation } from "react-i18next";

const alertDetailsAtom = atom<string>();

/** There is one alert details modal mounted, just change the target alert id */
export function useAlertDetails() {
  const [alertId, setAlertId] = useAtom(alertDetailsAtom);
  return {
    alertId,
    open: (alertId: string) => setAlertId(alertId),
    close: () => setAlertId(undefined),
  };
}

export default function AlertDetails({
  alertId: __alertId,
}: {
  alertId?: string;
}) {
  const { alertId: _alertId, close } = useAlertDetails();
  const { t } = useTranslation(["common", "alerts"]);
  const alertId = __alertId ?? _alertId;
  // https://github.com/remix-run/react-router/discussions/9788#discussioncomment-4604278
  const navTo = (useLocation().key === "default" ? "/" : -1) as To;
  const nav = useNavigate();
  const onClose = __alertId ? () => nav(navTo) : close;
  return (
    <Drawer
      opened={!!alertId}
      onClose={onClose}
      styles={{
        content: {
          flex: "none",
          width: 1400,
          maxWidth: "calc(100vw - 2rem)",
          height: "fit-content",
        },
      }}
      withCloseButton={false}
    >
      {/* The drawer is mounted outside the page's boundary: an
          alert failing to render must not unmount the app. */}
      {alertId && (
        <ErrorBoundary
          label={t("alerts:thisAlert")}
          resetKey={alertId}
          actions={
            <Button variant="outline" onClick={onClose}>
              {t("common:close")}
            </Button>
          }
        >
          <AlertDetailsContent
            id={alertId}
            close={onClose}
            // On the standalone page the link navigates on its own,
            // in drawer mode the drawer must be dismissed as well.
            onNavigate={__alertId ? undefined : close}
          />
        </ErrorBoundary>
      )}
    </Drawer>
  );
}

export function AlertDetailsContent({
  id,
  close,
  onNavigate,
}: {
  id: string;
  close: () => void;
  onNavigate?: () => void;
}) {
  const { data: alert } = useRead(
    "GetAlert",
    { id },
    { refetchInterval: 10_000 },
  );

  const isAdmin = useUser().data?.admin ?? false;
  const inv = useInvalidate();
  const { t } = useTranslation(["common", "alerts"]);
  const { mutate: closeAlert, isPending: closePending } = useWrite(
    "CloseAlert",
    {
      onSuccess: () => {
        inv(["ListAlerts"], ["GetAlert"]);
        notifications.show({ message: t("alerts:closedAlert") });
        close();
      },
    },
  );

  if (!alert) {
    return <LoadingScreen mt="0" h="50vh" />;
  }

  const RC =
    alert.target.type === "System"
      ? null
      : ResourceComponents[alert.target.type];

  return (
    <Stack gap="xl" m="md">
      {/** HEADER */}
      <Group justify="space-between">
        <Text fz="h1">{fmtUpperCamelcase(alert.data.type)}</Text>
        <ActionIcon size="lg" variant="filled" color="red" onClick={close}>
          <ICONS.Clear size="1.3rem" />
        </ActionIcon>
      </Group>

      {/** DETAILS */}
      <Stack gap="sm">
        {/** RESOURCE / VERSION */}
        <Group gap="xs">
          {RC ? (
            <ResourceLink
              type={alert.target.type as UsableResource}
              id={alert.target.id}
              onClick={onNavigate}
              fz="md"
            />
          ) : (
            <Group gap="xs" wrap="nowrap">
              <ICONS.Settings size="1rem" />
              {t("common:system")}
            </Group>
          )}
        </Group>

        {/** DATE / DURATION / COPY LINK */}
        <Group>
          <Group gap="xs" wrap="nowrap">
            <ICONS.Calendar size="1rem" />
            {fmtDateWithMinutes(new Date(alert.ts))}
          </Group>
          <Group gap="xs" wrap="nowrap">
            <Clock size="1rem" />
            {alert.resolved_ts
              ? fmtDuration(alert.ts, alert.resolved_ts)
              : t("common:ongoing")}
          </Group>
          <CopyButton
            content={`${location.origin}/alerts/${alert._id?.$oid}`}
            icon={<Link2 size="1rem" />}
            label={t("common:shareableLink")}
          />
        </Group>

        {isAdmin && !alert.resolved && (
          <ConfirmButton
            icon={<ICONS.Delete size="1rem" />}
            onClick={() => {
              const alertId = alert._id?.$oid;
              if (alertId) closeAlert({ id: alertId });
            }}
            loading={closePending}
            confirmProps={{ variant: "filled", color: "red" }}
          >
            {t("alerts:closeAlert")}
          </ConfirmButton>
        )}
      </Stack>

      {/** Alert data */}
      <MonacoEditor
        value={JSON.stringify(alert.data.data, undefined, 2)}
        language="json"
        readOnly
      />
    </Stack>
  );
}
