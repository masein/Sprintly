import { describe, expect, it } from "vitest";
import { splitMentions } from "./mentions";

describe("splitMentions", () => {
  it("returns plain text as one run", () => {
    expect(splitMentions("nothing to see")).toEqual([{ text: "nothing to see" }]);
    expect(splitMentions("")).toEqual([]);
  });

  it("marks mentions and keeps the text around them", () => {
    expect(splitMentions("thanks @alice and @bob_2!")).toEqual([
      { text: "thanks " },
      { text: "@alice", handle: "alice" },
      { text: " and " },
      { text: "@bob_2", handle: "bob_2" },
      { text: "!" },
    ]);
  });

  it("handles a mention at the very start and adjacent mentions", () => {
    expect(splitMentions("@alice @carol")).toEqual([
      { text: "@alice", handle: "alice" },
      { text: " " },
      { text: "@carol", handle: "carol" },
    ]);
  });

  it("leaves emails and too-short handles alone", () => {
    expect(splitMentions("mail me@example.com or @ab")).toEqual([
      { text: "mail me@example.com or @ab" },
    ]);
  });

  it("puts the pieces back together unchanged", () => {
    const text = "line one @alice\nline two (@bob_2), done";
    expect(splitMentions(text).map((p) => p.text).join("")).toBe(text);
  });
});
