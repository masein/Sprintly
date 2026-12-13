import { describe, expect, it } from "vitest";
import { PRIORITIES, columnLabel, statusWord } from "./taskFields";

describe("columnLabel", () => {
  it("is just the name when the name already says the category", () => {
    expect(columnLabel({ name: "To do", category: "todo" })).toBe("To do");
    expect(columnLabel({ name: "In progress", category: "in_progress" })).toBe("In progress");
    expect(columnLabel({ name: "In Progress", category: "in_progress" })).toBe("In Progress");
    expect(columnLabel({ name: "Done", category: "done" })).toBe("Done");
    expect(columnLabel({ name: "Code review", category: "review" })).toBe("Code review");
  });

  it("adds the category when the name hides it", () => {
    expect(columnLabel({ name: "Verified", category: "done" })).toBe("Verified · done");
    expect(columnLabel({ name: "Blocked", category: "in_progress" })).toBe("Blocked · in progress");
  });
});

describe("statusWord", () => {
  it("spells statuses the way people read them", () => {
    expect(statusWord("in_progress")).toBe("in progress");
    expect(statusWord("todo")).toBe("todo");
  });
});

describe("PRIORITIES", () => {
  it("lists every priority once, most urgent first", () => {
    expect(PRIORITIES.map((p) => p.value)).toEqual(["p0", "p1", "p2", "p3"]);
  });
});
