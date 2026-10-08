import Tags from "@/components/tags";
import { tagColor } from "@/lib/color";
import { useInvalidate, useListItem, useRead, useWrite } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { filterBySplit } from "mogh_ui";
import {
  ActionIcon,
  Box,
  Center,
  Combobox,
  Divider,
  Group,
  Text,
} from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { MinusCircle } from "lucide-react";
import { ResourceComponents, UsableResourceTarget } from ".";
import { useSearchCombobox, useShiftKeyListener } from "mogh_ui";

export const ResourceTags = ({
  target,
  click_to_delete,
  disabled,
}: {
  target: UsableResourceTarget;
  click_to_delete?: boolean;
  disabled?: boolean;
}) => {
  const inv = useInvalidate();
  const { type, id } = target;
  const resource = useListItem(type, id);
  const { mutate } = useWrite("UpdateResourceMeta", {
    onSuccess: () => {
      inv([`List${type}s`]);
      notifications.show({ message: "Removed tag" });
    },
  });
  return (
    <Tags
      tagIds={resource?.tags}
      onBadgeClick={(tag_id) => {
        if (!click_to_delete) return;
        if (disabled) return;
        mutate({
          target,
          tags: resource!.tags.filter((tag) => tag !== tag_id),
        });
      }}
      icon={!disabled && click_to_delete && <MinusCircle size="1rem" />}
    />
  );
};

export const AddResourceTags = (target: UsableResourceTarget) => {
  const { type, id } = target;
  const { search, setSearch, combobox } = useSearchCombobox();

  const inv = useInvalidate();

  const Components = ResourceComponents[type];
  const resource = Components.useListItem(id);

  useShiftKeyListener(
    "T",
    () => !combobox.dropdownOpened && combobox.openDropdown(),
  );

  const allTags = useRead("ListTags", {}).data ?? [];
  const allTagNames = allTags.map((tag) => tag.name);

  const { mutate: update } = useWrite("UpdateResourceMeta", {
    onSuccess: () => {
      inv([`List${type}s`]);
      notifications.show({ message: `Added tag ${search}`, color: "green" });
    },
  });

  const { mutateAsync: create } = useWrite("CreateTag", {
    onSuccess: () => {
      inv([`ListTags`]);
      notifications.show({ message: `Created tag ${search}`, color: "green" });
    },
  });

  const createTag = async (name: string) => {
    if (!name) {
      notifications.show({ message: "Must provide tag name in input" });
      return;
    }
    const tag = await create({ name });
    update({
      target,
      tags: [...(resource?.tags ?? []), tag._id!.$oid],
    });
  };

  if (!resource) {
    return null;
  }

  const filtered = filterBySplit(
    allTags.filter((tag) => !resource?.tags.includes(tag._id!.$oid)),
    search,
    (item) => item.name,
  ).sort((a, b) => {
    if (a.name > b.name) {
      return 1;
    } else if (a.name < b.name) {
      return -1;
    } else {
      return 0;
    }
  });

  return (
    <Combobox
      store={combobox}
      width={230}
      position="bottom-start"
      onOptionSubmit={(tag_id) => {
        if (tag_id === "Create") {
          createTag(search);
        } else {
          update({
            target,
            tags: [...(resource?.tags ?? []), tag_id],
          });
        }
        setSearch("");
      }}
    >
      <Combobox.Target>
        <ActionIcon
          variant="default"
          c="inherit"
          onClick={() => combobox.toggleDropdown()}
        >
          <ICONS.Create size="1rem" />
        </ActionIcon>
      </Combobox.Target>

      <Combobox.Dropdown>
        <Combobox.Search
          value={search}
          onChange={(e) => setSearch(e.target.value)}
          leftSection={<ICONS.Search size="1rem" />}
          placeholder="Search / Create"
          styles={{
            section: {
              marginRight: 4,
            },
          }}
        />
        <Combobox.Options mah={224} style={{ overflowY: "auto" }}>
          {filtered.map((tag) => {
            const tagId = tag._id?.$oid;
            if (tagId === undefined) return null;
            return (
              <Combobox.Option key={tagId} value={tagId}>
                <Group justify="space-between">
                  <Text>{tag.name}</Text>
                  <Box w={25} h={25} bg={tagColor(tag.color)} bdrs="md" />
                </Group>
              </Combobox.Option>
            );
          })}

          <Divider />

          <Combobox.Option
            value="Create"
            disabled={!search || allTagNames.includes(search)}
          >
            <Center>
              <ICONS.Create size="1rem" />
              Create Tag
            </Center>
          </Combobox.Option>
        </Combobox.Options>
      </Combobox.Dropdown>
    </Combobox>
  );
};
