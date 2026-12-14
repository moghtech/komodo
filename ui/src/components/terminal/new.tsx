import { SearchPicker } from "mogh_ui";
import { useLocalDraft, useWrite } from "@/lib/hooks";
import { filterBySplit } from "mogh_ui";
import { ICONS } from "@/lib/icons";
import {
  ActionIcon,
  Button,
  ButtonProps,
  Combobox,
  ComboboxProps,
  Divider,
  Group,
  Text,
} from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { Types } from "komodo_client";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useSearchCombobox } from "mogh_ui";
import { nextTerminalName } from "@/lib/links";

export interface NewTerminalProps extends ComboboxProps {
  target: Types.TerminalTarget;
  existingTerminals: string[] | undefined;
  refetchTerminals: () => void;
  setSelected: (value: { selected: string | undefined }) => void;
  services?: string[];
  targetProps?: ButtonProps;
}

const BASE_COMMANDS = ["sh", "bash"];

export default function NewTerminal({
  target,
  existingTerminals,
  refetchTerminals,
  setSelected,
  services,
  position = "bottom-start",
  targetProps,
  ...comboboxProps
}: NewTerminalProps) {
  const { t } = useTranslation("resources");
  const [service, setService] = useState<string | undefined>(undefined);
  const { mutateAsync: createTerminal } = useWrite("CreateTerminal", {
    onSuccess: () =>
      notifications.show({
        message: t("terminalCreated"),
        color: "green",
      }),
  });

  const picker = useSearchCombobox();
  const { search, combobox } = picker;

  const create = async (command: string | undefined, isServer: boolean) => {
    if (!existingTerminals) return;
    const name = nextTerminalName(command, service, existingTerminals);
    await createTerminal({
      // Only Stack targets are given services to choose from.
      target:
        service && target.type === "Stack"
          ? { ...target, params: { ...target.params, service } }
          : target,
      name,
      command,
      mode:
        !isServer && !command
          ? Types.ContainerTerminalMode.Attach
          : Types.ContainerTerminalMode.Exec,
    });
    refetchTerminals();
    setTimeout(() => {
      setSelected({
        selected: name,
      });
    }, 100);
  };

  const isServer = target.type === "Server";

  const defaultCommands = isServer
    ? BASE_COMMANDS
    : [...BASE_COMMANDS, "attach"];
  // The custom commands are kept under the user, and cleared with the
  // user's drafts on sign out (see lib/drafts.ts): a command line is
  // where credentials get pasted (`mysql -uroot -p...`), and the list
  // was shown to every user of the browser.
  const [commands, setCommands] = useLocalDraft({
    key: isServer ? "server-commands-v2" : "container-commands-v2",
    defaultValue: defaultCommands,
  });
  const filtered = filterBySplit(commands, search, (item) => item);

  return (
    <SearchPicker
      picker={picker}
      position={position}
      onOptionSubmit={(command) => {
        if (!!services && !service) {
          setService(command);
        } else {
          create(
            command === "Default" || (!isServer && command === "attach")
              ? undefined
              : command === "Custom"
                ? search
                : command,
            isServer,
          ).then(() => {
            combobox.closeDropdown();
            setService(undefined);
          });
        }
      }}
      onClose={() => setService(undefined)}
      searchPlaceholder={
        !!services && !service ? t("selectService") : t("selectCommand")
      }
      {...comboboxProps}
      target={
        <Button
          leftSection={<ICONS.Create size="1rem" />}
          onClick={() => combobox.toggleDropdown()}
          {...targetProps}
        >
          {t("new")}
        </Button>
      }
    >
      {!!services &&
        !service &&
        services.map((service) => (
          <Combobox.Option key={service} value={service}>
            <Text>{service}</Text>
          </Combobox.Option>
        ))}
      {(!services || !!service) && (
        <>
          {isServer && !search && (
            <Combobox.Option value="Default">{t("default")}</Combobox.Option>
          )}
          {filtered.map((command) => (
            <Combobox.Option key={command} value={command}>
              <Group justify="space-between" wrap="nowrap">
                <Text>{command}</Text>
                {!defaultCommands.includes(command) && (
                  <ActionIcon
                    size="sm"
                    variant="subtle"
                    color="red"
                    aria-label={`${t("remove")} ${command}`}
                    title={t("remove")}
                    onClick={(e) => {
                      // Not a pick of the option.
                      e.stopPropagation();
                      setCommands((commands) =>
                        commands.filter((c) => c !== command),
                      );
                    }}
                  >
                    <ICONS.Remove size="0.9rem" />
                  </ActionIcon>
                )}
              </Group>
            </Combobox.Option>
          ))}

          <Divider />

          <Combobox.Option
            value="Custom"
            disabled={!search || commands.includes(search)}
            onSelect={() => setCommands((c) => [...c, search])}
          >
            <Group justify="center" gap="xs">
              <ICONS.Create size="1rem" />
              {t("custom")}
            </Group>
          </Combobox.Option>
        </>
      )}
    </SearchPicker>
  );
}
