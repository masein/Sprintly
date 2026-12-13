import { describe, expect, it } from "vitest";
import { confirmsProjectDelete, splitArchived } from "./projects";

describe("confirmsProjectDelete", () => {
  it("takes the exact project name", () => {
    expect(confirmsProjectDelete("Sprintly Development", "Sprintly Development")).toBe(true);
    expect(confirmsProjectDelete("  Sprintly Development ", "Sprintly Development")).toBe(true);
  });

  it("takes the word DELETE", () => {
    expect(confirmsProjectDelete("DELETE", "Roozaneh")).toBe(true);
  });

  it("is exact about both", () => {
    expect(confirmsProjectDelete("delete", "Roozaneh")).toBe(false);
    expect(confirmsProjectDelete("roozaneh", "Roozaneh")).toBe(false);
    expect(confirmsProjectDelete("Roozane", "Roozaneh")).toBe(false);
  });

  it("is never confirmed by nothing, even for a blank name", () => {
    expect(confirmsProjectDelete("", "Roozaneh")).toBe(false);
    expect(confirmsProjectDelete("   ", "  ")).toBe(false);
  });
});

describe("splitArchived", () => {
  it("keeps each group in the order it came in", () => {
    const list = [
      { key: "A", archived_at: null },
      { key: "B", archived_at: "2026-12-01T00:00:00Z" },
      { key: "C", archived_at: null },
      { key: "D", archived_at: "2026-12-02T00:00:00Z" },
    ];
    const { active, archived } = splitArchived(list);
    expect(active.map((p) => p.key)).toEqual(["A", "C"]);
    expect(archived.map((p) => p.key)).toEqual(["B", "D"]);
  });
});
