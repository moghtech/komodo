import ServerIdsField from "@/components/config/server-ids";
import {
  useRead,
  useWrite,
  useLocalDraft,
  useConfigCanWrite,
} from "@/lib/hooks";
import { Config } from "mogh_ui";
import { Types } from "komodo_client";

export default function ServerBuilderConfig({ id }: { id: string }) {
  const canWrite = useConfigCanWrite({ type: "Builder", id });
  const config = useRead("GetBuilder", { builder: id }).data?.config;
  const [update, setUpdate] = useLocalDraft<Partial<Types.ServerBuilderConfig>>(
    {
      key: `server-builder-${id}-update-v1`,
      defaultValue: {},
      readOnly: !canWrite,
    },
  );
  const { mutateAsync } = useWrite("UpdateBuilder");

  if (!config) return null;

  // `canWrite` includes `ui_write_disabled` (also for admins).
  const disabled = !canWrite;

  return (
    <Config
      disabled={disabled}
      original={config.params as Types.ServerBuilderConfig}
      update={update}
      setUpdate={setUpdate}
      onSave={async () => {
        await mutateAsync({ id, config: { type: "Server", params: update } });
      }}
      groups={{
        "": [
          {
            label: "Server",
            labelHidden: true,
            fields: {
              server_ids: (serverIds, set) => (
                <ServerIdsField
                  label="Select Servers"
                  description="If multiple servers are configured, builds will be distributed among them."
                  serverIds={serverIds}
                  set={(server_ids) => set({ server_ids })}
                  disabled={disabled}
                />
              ),
            },
          },
        ],
      }}
    />
  );
}
