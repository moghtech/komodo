import { ReactNode, useState } from "react";
import { useNavigate } from "react-router-dom";
import { usePermissionLevel, useRead, useWrite } from "@/lib/hooks";
import { copyServerNote } from "@/lib/server-identity";
import { UsableResource } from ".";
import { notifications } from "@mantine/notifications";
import { usableResourcePath } from "@/lib/utils";
import { CreateModal } from "mogh_ui";
import { Divider, Stack, Text, TextInput } from "@mantine/core";
import ResourceSelector from "./selector";
import { Types } from "komodo_client";
import { Copy } from "lucide-react";

export interface NewResourceProps<Config> {
  config?: () => Partial<Config>;
  /**
   * The config the page's context gives (eg. its server, its build),
   * applied with `Update<Type>` to a resource made from a template:
   * `Copy<Type>` only takes the name, so the copy has the template's.
   */
  copyConfig?: () => Partial<Config>;
  copyId?: string;
  type: UsableResource;
  readableType?: string;
  name?: string;
  extraInputs?: ReactNode;
  showTemplateSelector?: boolean;
}

export default function NewResource<Config>({
  config,
  copyConfig,
  copyId = "",
  type,
  readableType,
  name: _name = "",
  extraInputs,
  showTemplateSelector: _showTemplateSelector = true,
}: NewResourceProps<Config>) {
  const nav = useNavigate();
  const showTemplateSelector =
    (useRead(`List${type}s`, {
      query: { templates: Types.TemplatesQueryBehavior.Only },
    }).data?.length ?? 0) > 0;

  const { mutateAsync: create, isPending: createPending } = useWrite(
    `Create${type}`,
  );

  const { mutateAsync: copy, isPending: copyPending } = useWrite(`Copy${type}`);

  const { mutateAsync: update, isPending: updatePending } = useWrite(
    `Update${type}`,
  );

  const [templateId, setTemplateId] = useState(copyId);
  const [name, setName] = useState(_name);

  const placeholderType =
    type === "ResourceSync" ? "resource-sync" : type.toLowerCase();

  const onConfirm = async () => {
    if (!name.trim()) {
      notifications.show({ message: "Name cannot be empty", color: "red" });
      return false;
    }
    let resourceId: string | undefined;
    try {
      const result = templateId
        ? await copy({ name: name.trim(), id: templateId })
        : await create({ name: name.trim(), config: config?.() ?? {} });
      resourceId = result._id?.$oid;
      const context =
        templateId && resourceId
          ? missingConfig(result.config, copyConfig?.())
          : undefined;
      if (resourceId && context) {
        // Shows its own error if it fails, the copy exists either way.
        await update({ id: resourceId, config: context }).catch(() => {});
      }
    } catch {
      notifications.show({ message: "Unexpected error.", color: "red" });
      return false;
    }
    if (resourceId) {
      nav(`/${usableResourcePath(type)}/${resourceId}`);
    }
    return true;
  };

  return (
    <CreateModal
      entityType={readableType ?? type}
      onConfirm={onConfirm}
      disabled={false}
      loading={createPending || copyPending || updatePending}
      openShiftKeyListener="N"
      leftSection={copyId && <Copy size="1rem" />}
      configSection={() => (
        <Stack>
          <TextInput
            autoFocus
            placeholder={`${placeholderType}-name`}
            value={name}
            onChange={(e) => setName(e.target.value)}
            onKeyDown={(e) => {
              if (!name) {
                return;
              }
              if (e.key === "Enter") {
                onConfirm();
              }
            }}
            error={!name.trim() && "Enter name"}
          />

          {!templateId && extraInputs}

          {(!!copyId || (_showTemplateSelector && showTemplateSelector)) && (
            <>
              {!templateId && extraInputs && <Divider />}
              <ResourceSelector
                type={type}
                selected={templateId}
                onSelect={setTemplateId}
                templates={
                  copyId ? undefined : Types.TemplatesQueryBehavior.Only
                }
                wrapperProps={
                  copyId
                    ? {
                        label: (
                          <Text mb="4" size="sm" c="dimmed">
                            Copy Source
                          </Text>
                        ),
                      }
                    : undefined
                }
                placeholder="Select Template"
                targetProps={{ w: "100%", maw: "100%" }}
                width="target"
                position="bottom"
                disabled={!!copyId}
                clearable
              />
            </>
          )}

          {type === "Server" && templateId && (
            <CopyServerNote sourceId={templateId} />
          )}
        </Stack>
      )}
    >
      {copyId ? "Copy" : null}
    </CreateModal>
  );
}

/**
 * What a copy of the Server `sourceId` (or a Server made from it as a
 * template) won't get ([copyServerNote]).
 */
function CopyServerNote({ sourceId }: { sourceId: string }) {
  const note = copyServerNote(
    usePermissionLevel({ type: "Server", id: sourceId }),
  );
  if (!note) return null;
  return (
    <Text c="dimmed" fz="sm">
      {note}
    </Text>
  );
}

/**
 * The fields of `context` which `config` doesn't have yet. Objects
 * match in part, eg. a Deployment's image of the same build keeps the
 * template's version.
 */
function missingConfig(
  config: unknown,
  context: object | undefined,
): Record<string, unknown> | undefined {
  if (!context) return undefined;
  const missing = Object.entries(context).filter(
    ([key, value]) =>
      value !== undefined &&
      !hasValues((config as Record<string, unknown> | undefined)?.[key], value),
  );
  return missing.length ? Object.fromEntries(missing) : undefined;
}

function hasValues(value: unknown, wanted: unknown): boolean {
  if (wanted && typeof wanted === "object" && !Array.isArray(wanted)) {
    return (
      !!value &&
      typeof value === "object" &&
      Object.entries(wanted).every(([key, wanted]) =>
        hasValues((value as Record<string, unknown>)[key], wanted),
      )
    );
  }
  return JSON.stringify(value) === JSON.stringify(wanted);
}
