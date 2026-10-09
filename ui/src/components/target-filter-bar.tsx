import ResourceTypeSelector from "@/components/resource-type-selector";
import { ICONS } from "@/lib/icons";
import { UsableResource } from "@/resources";
import ResourceSelector from "@/resources/selector";
import { ActionIcon, Group, Pagination, Select } from "@mantine/core";
import { fmtUpperCamelcase } from "mogh_ui";
import { ReactNode } from "react";
import { SetURLSearchParams } from "react-router-dom";

export interface TargetFilterBarProps {
  /** The page's url search params, which hold the filters. */
  params: URLSearchParams;
  setParams: SetURLSearchParams;
  /** The url key of the third filter (eg. `operation`). */
  valueKey: string;
  valuePlaceholder: string;
  /** Its values for the picked resource type (all without one). */
  values: string[];
  /** More filters, before the reset button. */
  children?: ReactNode;
  page: number;
  setPage: (page: number) => void;
  hasNextPage: boolean;
}

/**
 * The filters of the Updates and Alerts pages: resource type, resource,
 * a value whose choices follow the type (operation / alert type), reset
 * and pagination, all kept in the url.
 */
export default function TargetFilterBar({
  params,
  setParams,
  valueKey,
  valuePlaceholder,
  values,
  children,
  page,
  setPage,
  hasNextPage,
}: TargetFilterBarProps) {
  const type = (params.get("type") as UsableResource | null) ?? null;
  const id = params.get("id");
  const value = params.get(valueKey);
  const update = (change: (params: URLSearchParams) => void) => {
    const next = new URLSearchParams(params.toString());
    change(next);
    setParams(next);
  };
  return (
    <Group>
      {/* RESOURCE TYPE */}
      <ResourceTypeSelector
        value={type}
        onChange={(type) =>
          update((p) => {
            if (type) {
              p.set("type", type);
            } else {
              p.delete("type");
            }
            p.delete("id");
            // Its choices depend on the type.
            p.delete(valueKey);
          })
        }
      />

      {/* RESOURCE ID */}
      {type && (
        <ResourceSelector
          type={type}
          selected={id ?? undefined}
          onSelect={(id) =>
            update((p) => (id === "" ? p.delete("id") : p.set("id", id)))
          }
          targetProps={{ w: { base: "100%", xs: 250 } }}
        />
      )}

      {/* OPERATION / ALERT TYPE */}
      <Select
        value={value}
        placeholder={valuePlaceholder}
        onChange={(value) =>
          update((p) => (value ? p.set(valueKey, value) : p.delete(valueKey)))
        }
        data={values.map((value) => ({
          value,
          label: fmtUpperCamelcase(value),
        }))}
        w={{ base: "100%", xs: 250 }}
        searchable
        clearable
      />

      {children}

      {/* RESET */}
      <ActionIcon
        onClick={() => setParams({})}
        variant="filled"
        color="red"
        disabled={!params.size}
        aria-label="Reset filters"
      >
        <ICONS.Clear size="1rem" />
      </ActionIcon>

      {/* PAGINATION */}
      <Pagination.Root
        total={hasNextPage ? page + 2 : page + 1}
        value={page + 1}
        onChange={(page) => setPage(page - 1)}
      >
        <Group gap="0.2rem" justify="center">
          <Pagination.First />
          <Pagination.Previous />
          <Pagination.Items />
          <Pagination.Next />
        </Group>
      </Pagination.Root>
    </Group>
  );
}
