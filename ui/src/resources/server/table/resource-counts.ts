import { sendRead, useIsAuthenticated } from "@/lib/hooks";
import { SERVER_RESOURCE_COUNTS_KEY } from "@/lib/server-resource-counts";
import { useQuery } from "@tanstack/react-query";

/**
 * How many Stacks, Deployments and Repos each of these Servers has,
 * counted by Core (`GetServerResourceCounts`, over the resources the
 * user can read). Refetched when an Update can change the counts
 * (lib/socket.tsx), not with every `List*` refetch: the table loaded
 * every Stack, Deployment and Repo in three unbounded lists to count
 * them, again on each deploy message.
 */
export function useServerResourceCounts(serverIds: string[]) {
  const authenticated = useIsAuthenticated();
  return useQuery({
    queryKey: [...SERVER_RESOURCE_COUNTS_KEY, serverIds],
    queryFn: async () => {
      const counts = await sendRead("GetServerResourceCounts", {
        server_ids: serverIds,
      });
      const total: Record<string, number> = {};
      for (const { server_id, stacks, deployments, repos } of counts) {
        total[server_id] = stacks + deployments + repos;
      }
      return total;
    },
    enabled: authenticated && serverIds.length > 0,
    // Kept fresh by the messages, and on focus after a minute.
    staleTime: 60_000,
  });
}
