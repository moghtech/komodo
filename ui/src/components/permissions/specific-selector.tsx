import { listsEqual, multiSelectStyles } from "@/lib/utils";
import { UsableResource } from "@/resources";
import { Box, MultiSelect, MultiSelectProps } from "@mantine/core";
import { Types } from "komodo_client";
import { useState } from "react";

const ALL_PERMISSIONS_BY_TYPE: {
  [type: string]: Types.SpecificPermission[] | undefined;
} = {
  Swarm: [
    Types.SpecificPermission.Attach,
    Types.SpecificPermission.Inspect,
    Types.SpecificPermission.Logs,
  ],
  Server: [
    Types.SpecificPermission.Attach,
    Types.SpecificPermission.Inspect,
    Types.SpecificPermission.Logs,
    Types.SpecificPermission.Terminal,
    Types.SpecificPermission.Processes,
  ],
  Stack: [
    Types.SpecificPermission.Inspect,
    Types.SpecificPermission.Logs,
    Types.SpecificPermission.Terminal,
  ],
  Deployment: [
    Types.SpecificPermission.Inspect,
    Types.SpecificPermission.Logs,
    Types.SpecificPermission.Terminal,
  ],
  Build: [Types.SpecificPermission.Attach, Types.SpecificPermission.Inspect],
  Repo: [Types.SpecificPermission.Attach],
  Builder: [Types.SpecificPermission.Attach],
  ResourceSync: [Types.SpecificPermission.Inspect],
};

export interface SpecificPermissionSelectorProps extends Omit<
  MultiSelectProps,
  "onChange"
> {
  type: UsableResource;
  specific: Types.SpecificPermission[];
  onChange: (specific: Types.SpecificPermission[]) => void;
}

export default function SpecificPermissionSelector({
  type,
  specific,
  onChange,
  ...props
}: SpecificPermissionSelectorProps) {
  // The edit in progress, written on blur. It belongs to the
  // permissions it started from: once they change (another row's
  // permissions in this cell, a refetch, the level set to None), the
  // edit is dropped and the cell shows the new ones, so a blur never
  // writes one target's list onto another.
  const startedFrom = `${type}:${specific.join(",")}`;
  const [edit, setEdit] = useState<{
    startedFrom: string;
    specific: Types.SpecificPermission[];
  }>();
  const temp = edit?.startedFrom === startedFrom ? edit.specific : specific;
  return (
    <Box w={550}>
      <MultiSelect
        placeholder={!temp.length ? "Add specific permissions..." : undefined}
        value={temp}
        onChange={(value) =>
          setEdit({
            startedFrom,
            specific: value as Types.SpecificPermission[],
          })
        }
        onBlur={() => !listsEqual(specific, temp) && onChange(temp)}
        onClear={() => {
          setEdit({ startedFrom, specific: [] });
          onChange([]);
        }}
        data={ALL_PERMISSIONS_BY_TYPE[type]}
        clearable
        maw={500}
        styles={multiSelectStyles()}
        {...props}
      />
    </Box>
  );
}
