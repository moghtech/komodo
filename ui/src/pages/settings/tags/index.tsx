import NewTag from "@/components/tags/new";
import Tag from "@/components/tags/tag";
import { useRead, useSetTitle, useUser } from "@/lib/hooks";
import { DataTable } from "mogh_ui";
import { Group, Stack } from "@mantine/core";
import { useState } from "react";
import TagColorSelector from "./color-selector";
import DeleteTag from "./delete";
import { SearchInput } from "mogh_ui";

export default function SettingsTags() {
  useSetTitle("Tags");
  const user = useUser().data!;

  const [search, setSearch] = useState("");

  const tags = useRead("ListTags", {}).data;

  return (
    <Stack>
      <Group>
        <NewTag />
        <SearchInput value={search} onSearch={setSearch} />
      </Group>

      <DataTable
        tableKey="tags"
        data={tags?.filter((tag) => tag.name.includes(search)) ?? []}
        columns={[
          {
            header: "Name",
            accessorKey: "name",
            cell: ({ row }) => {
              return <Tag tag={row.original} size="md" fz="md" />;
            },
          },
          {
            header: "Color",
            cell: ({ row }) => {
              const tagId = row.original._id?.$oid;
              return (
                tagId && (
                  <TagColorSelector
                    tagId={tagId}
                    color={row.original.color!}
                    disabled={
                      !user.admin && row.original.owner !== user._id?.$oid
                    }
                  />
                )
              );
            },
          },
          // {
          //   header: "Owner",
          //   size: 200,
          //   cell: ({ row }) =>
          //     row.original.owner ? (
          //       <UserAvatar userId={row.original.owner} fz="md" />
          //     ) : (
          //       "Unknown"
          //     ),
          // },
          {
            header: "Delete",
            cell: ({ row }) => (
              <DeleteTag
                tagId={row.original._id!.$oid}
                disabled={!user.admin && row.original.owner !== user._id?.$oid}
              />
            ),
          },
        ]}
      />
    </Stack>
  );
}
