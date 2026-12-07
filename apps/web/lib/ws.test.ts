import type { QueryClient } from "@tanstack/react-query";
import { describe, expect, it, vi } from "vitest";
import { routeToQueryCache } from "./ws";

vi.mock("./api", () => ({ tryRefresh: vi.fn() }));

function cache() {
  const invalidateQueries = vi.fn();
  const qc = { invalidateQueries } as unknown as QueryClient;
  const keys = () => invalidateQueries.mock.calls.map(([q]) => q.queryKey);
  return { qc, keys };
}

describe("routeToQueryCache", () => {
  it("refreshes the agent's status and report when the agent reports", () => {
    const { qc, keys } = cache();
    routeToQueryCache({ event: "agent_status", data: { project_id: "p1" } }, qc);
    expect(keys()).toEqual([["agent"], ["agent-report"]]);
  });

  it("leaves the cache alone for events it does not know", () => {
    const { qc, keys } = cache();
    routeToQueryCache({ event: "presence_update", data: { project_id: "p1", task_id: null, user_id: "u", active: true } }, qc);
    expect(keys()).toEqual([]);
  });
});
