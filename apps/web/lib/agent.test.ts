import { describe, expect, it } from "vitest";
import { ago, agentHeadline, envLines, shortRef, type Agent } from "./agent";

const loop = (over: Partial<Agent["loop"]> = {}): Agent["loop"] => ({
  status: "running",
  milestone: "M14",
  stage: "build",
  detail: null,
  branch: null,
  pr_url: null,
  questions: [],
  ...over,
});

describe("ago", () => {
  const now = Date.parse("2026-12-06T12:00:00Z");
  it("picks the largest whole unit", () => {
    expect(ago("2026-12-06T11:59:48Z", now)).toBe("12s ago");
    expect(ago("2026-12-06T11:56:00Z", now)).toBe("4m ago");
    expect(ago("2026-12-06T09:00:00Z", now)).toBe("3h ago");
    expect(ago("2026-12-04T12:00:00Z", now)).toBe("2d ago");
  });
  it("says never for nothing, and never goes negative on clock skew", () => {
    expect(ago(null, now)).toBe("never");
    expect(ago("2026-12-06T12:00:05Z", now)).toBe("0s ago");
  });
});

describe("agentHeadline", () => {
  it("says what the loop said, and where", () => {
    expect(agentHeadline({ liveness: "live", loop: loop() })).toBe("running · M14 · build");
    expect(agentHeadline({ liveness: "stale", loop: loop({ status: "waiting_merge", stage: null }) })).toBe(
      "waiting for merge · M14",
    );
  });
  it("counts the questions a blocked loop is waiting on", () => {
    const questions = [{ id: "Q1", text: "a" }, { id: "Q2", text: "b" }];
    expect(agentHeadline({ liveness: "live", loop: loop({ status: "blocked", questions }) })).toBe(
      "blocked on 2 questions · M14 · build",
    );
    expect(
      agentHeadline({ liveness: "live", loop: loop({ status: "blocked", questions: questions.slice(0, 1), milestone: null, stage: null }) }),
    ).toBe("blocked on 1 question");
  });
  it("has nothing to say before the first report", () => {
    expect(agentHeadline({ liveness: "never", loop: loop({ status: null }) })).toBe("waiting for the first report");
  });
});

describe("shortRef", () => {
  it("drops the workstream prefix and nothing else", () => {
    expect(shortRef("M14.T3", "M14")).toBe("T3");
    expect(shortRef("M14.T3", "M1")).toBe("M14.T3");
    expect(shortRef("M14.", "M14")).toBe("M14.");
    expect(shortRef("T3", "M14")).toBe("T3");
  });
});

describe("envLines", () => {
  it("is the two settings the loop reads", () => {
    expect(envLines("https://sprintly.example", "sla_abc")).toBe(
      "SPRINTLY_URL=https://sprintly.example\nSPRINTLY_TOKEN=sla_abc\n",
    );
  });
});
