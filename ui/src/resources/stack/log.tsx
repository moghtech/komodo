import LogSection, { LogSectionProps } from "@/components/log-section";
import { useRead } from "@/lib/hooks";
import { multiSelectStyles } from "@/lib/utils";
import { ICONS } from "@/lib/icons";
import { MultiSelect, Select } from "@mantine/core";
import { useLocalStorage } from "@mantine/hooks";
import { useStack } from ".";

export interface StackLogProps extends Omit<LogSectionProps, "target"> {
  id: string;
}

export default function StackLog({ id, ...props }: StackLogProps) {
  const isSwarm = !!useStack(id)?.info.swarm_id;
  const [selectedServices, setServices] = useLocalStorage<string[]>({
    key: `stack-${id}-log-services-v1`,
    defaultValue: [],
  });
  // Only a service on the host has a log. The Stack also lists the
  // services which aren't: just added to its files, or missing.
  const allServices = useRead("ListStackServices", { stack: id })
    .data?.filter((s) => s.container || s.swarm_service)
    .map((s) => s.service);
  // A Swarm Stack's log is one service's: the one picked, while it is
  // still a service of the Stack, else the first. None until the
  // services are known (it sent `services: [null]`, which Core refused,
  // and forever for a Stack without services).
  const swarmService =
    selectedServices[0] && allServices?.includes(selectedServices[0])
      ? selectedServices[0]
      : allServices?.[0];
  return (
    <LogSection
      disabled={isSwarm && !swarmService}
      disabledText={
        allServices ? "The Stack has no services" : "Loading the services..."
      }
      target={{
        type: "Stack",
        stackId: id,
        services: isSwarm
          ? swarmService
            ? [swarmService]
            : []
          : selectedServices,
      }}
      extraController={
        isSwarm ? (
          <Select
            leftSection={<ICONS.Service size="1rem" />}
            placeholder={selectedServices?.length ? undefined : "All services"}
            value={swarmService ?? null}
            data={allServices}
            onChange={(service) => service && setServices([service])}
            w={{ base: 200, lg: 250 }}
            searchable
          />
        ) : (
          <MultiSelect
            leftSection={<ICONS.Service size="1rem" />}
            placeholder={selectedServices?.length ? undefined : "All services"}
            value={selectedServices}
            data={allServices}
            onChange={setServices}
            styles={multiSelectStyles()}
            maw={{ base: "100%", xs: 400 }}
            searchable
            clearable
          />
        )
      }
      {...props}
    />
  );
}
