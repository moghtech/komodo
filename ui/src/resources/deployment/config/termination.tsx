import { ConfigItem, ConfigNumberInput } from "mogh_ui";
import { Select } from "@mantine/core";
import { Types } from "komodo_client";

export function TerminationSignal({
  arg,
  set,
  disabled,
}: {
  arg?: Types.TerminationSignal;
  set: (input: Partial<Types.DeploymentConfig>) => void;
  disabled: boolean;
}) {
  return (
    <ConfigItem label="Default termination signal">
      <Select
        value={arg}
        onChange={(value) =>
          value && set({ termination_signal: value as Types.TerminationSignal })
        }
        disabled={disabled}
        placeholder="Select signal"
        data={Object.values(Types.TerminationSignal).reverse()}
        w={{ base: "100%", xs: "fit-content" }}
      />
    </ConfigItem>
  );
}

/** Core's `termination_timeout` is an i32. */
const MAX_TIMEOUT_SECONDS = 2_147_483_647;

export function TerminationTimeout({
  arg,
  set,
  disabled,
}: {
  arg: number;
  set: (input: Partial<Types.DeploymentConfig>) => void;
  disabled: boolean;
}) {
  return (
    <ConfigItem
      label="Termination timeout"
      description="Seconds 'docker stop' waits for the container to stop before killing it."
    >
      <ConfigNumberInput
        w={160}
        value={arg}
        onValueChange={(termination_timeout) => set({ termination_timeout })}
        min={0}
        max={MAX_TIMEOUT_SECONDS}
        allowDecimal={false}
        rightSection="seconds"
        rightSectionWidth={70}
        aria-label="Termination timeout in seconds"
        disabled={disabled}
      />
    </ConfigItem>
  );
}
