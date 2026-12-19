import ServerIdsField from "@/components/config/server-ids";
import { linksGroup } from "@/components/config/links";
import { useWrite, useLocalDraft, useConfigCanWrite } from "@/lib/hooks";
import { ReactNode } from "react";
import { useFullSwarm } from ".";
import { Types } from "komodo_client";
import { Config, ConfigItem } from "mogh_ui";
import ConfigMaintenanceWindows from "@/components/maintenance-windows";

export default function SwarmConfig({
  id,
  titleOther,
}: {
  id: string;
  titleOther: ReactNode;
}) {
  const canWrite = useConfigCanWrite({ type: "Swarm", id });
  const swarm = useFullSwarm(id);
  const config = swarm?.config;
  const [update, setUpdate] = useLocalDraft<Partial<Types.SwarmConfig>>({
    key: `swarm-${id}-update-v1`,
    defaultValue: {},
    readOnly: !canWrite,
  });
  const { mutateAsync } = useWrite("UpdateSwarm");

  if (!config) return null;

  // `canWrite` includes `ui_write_disabled` (also for admins).
  const disabled = !canWrite;

  return (
    <Config
      titleOther={titleOther}
      disabled={disabled}
      original={config}
      update={update}
      setUpdate={setUpdate}
      onSave={() => mutateAsync({ id, config: update })}
      groups={{
        "": [
          {
            label: "Managers",
            labelHidden: true,
            fields: {
              server_ids: (serverIds, set) => (
                <ServerIdsField
                  label="Manager Nodes"
                  description="Select the Servers which have joined the Swarm as Manager Nodes."
                  serverIds={serverIds}
                  set={(server_ids) => set({ server_ids })}
                  disabled={disabled}
                />
              ),
            },
          },
          {
            label: "Alerts",
            labelHidden: true,
            fields: {
              send_unhealthy_alerts: {
                description: "Send alerts when the Swarm is unhealthy",
              },
              maintenance_windows: (values, set) => {
                return (
                  <ConfigItem
                    label="Maintenance"
                    description={
                      <>
                        Configure maintenance windows to temporarily disable
                        alerts during scheduled maintenance periods. When a
                        maintenance window is active, alerts from this swarm
                        will be suppressed.
                      </>
                    }
                  >
                    <ConfigMaintenanceWindows
                      windows={values ?? []}
                      onUpdate={(maintenance_windows) =>
                        set({ maintenance_windows })
                      }
                      disabled={disabled}
                    />
                  </ConfigItem>
                );
              },
            },
          },
          linksGroup<Types.SwarmConfig>(disabled),
        ],
      }}
    />
  );
}
