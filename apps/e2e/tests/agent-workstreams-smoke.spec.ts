// F19 smoke: a lead creates the agent's key from the empty state, the agent
// syncs with it (the same call autoloop makes), and the workstreams page shows
// its roadmap — live, read-only, apart from the team's board.
//
// Pre-reqs: dev stack up (`just up`), SPRINTLY_OPEN_SIGNUP=true.

import { test, expect, request, type Page } from "@playwright/test";

function rand(): string {
  return Math.random().toString(36).slice(2, 8);
}

async function fill(page: Page, label: string, value: string) {
  await page.getByLabel(label, { exact: false }).fill(value);
}

const SNAPSHOT = {
  loop: {
    status: "blocked",
    milestone: "M2",
    stage: "task",
    branch: "autoloop/M2",
    questions: [{ id: "Q1", text: "Which PLC vendor first?" }],
  },
  workstreams: [
    { ref: "M1", title: "Device registry", status: "done" },
    {
      ref: "M2",
      title: "Access management",
      status: "in_progress",
      tasks: [
        { ref: "M2.T1", title: "Implement authentication flow", state: "in_progress", reopened: true },
        { ref: "M2.T2", title: "Validate permissions", state: "verification" },
        { ref: "M2.T3", title: "Update roles", state: "done" },
        { ref: "M2.T4", title: "Add access UI", state: "planned" },
      ],
    },
    { ref: "M3", title: "Live PLC data", status: "planned" },
  ],
};

test.describe("F19 agent workstreams smoke", () => {
  test("key from the empty state, a sync, and a read-only board", async ({ page, baseURL }) => {
    // The page hears of a sync over the socket, or on its next 30 s refetch when the socket has not
    // yet learnt of a project this new. Either way no reload; allow for the slower one.
    test.setTimeout(90_000);
    const handle = `e2e${rand()}`;
    const key = `AW${rand().slice(0, 3).toUpperCase()}`;

    await test.step("register and create a project", async () => {
      await page.goto("/register");
      await fill(page, "Display name", "Agent Lead");
      await fill(page, "Handle", handle);
      await fill(page, "Email", `${handle}@sprintly.test`);
      await fill(page, "Password", "correct-horse-battery-staple");
      await page.getByRole("button", { name: /\$ git init account/ }).click();
      await expect(page).toHaveURL(/\/(me\/day)?$/);

      await page.goto("/projects");
      await page.getByRole("button", { name: /new project/i }).first().click();
      const dialog = page.getByRole("dialog");
      await dialog.getByLabel("Name").fill("Agent Demo");
      await dialog.getByLabel(/^Key/).fill(key);
      await dialog.getByRole("button", { name: /\$ git init project/ }).click();
      await expect(page).toHaveURL(new RegExp(`/projects/${key}$`));
    });

    let agentKey = "";
    await test.step("the empty state offers the key; it is shown once", async () => {
      await page.getByRole("link", { name: /agent workstreams/i }).click();
      await expect(page).toHaveURL(new RegExp(`/projects/${key}/workstreams$`));
      await expect(page.getByTestId("agent-empty")).toBeVisible();

      await page.getByRole("button", { name: /create agent key/i }).click();
      const dialog = page.getByRole("dialog", { name: "agent key" });
      await dialog.getByRole("button", { name: /\$ create key/ }).click();
      agentKey = ((await dialog.getByTestId("agent-key").textContent()) ?? "").trim();
      expect(agentKey).toMatch(/^sla_/);
      await expect(dialog.getByTestId("agent-env")).toContainText(`SPRINTLY_TOKEN=${agentKey}`);

      // Closed and reopened, the key is gone for good.
      await dialog.getByRole("button", { name: "Close" }).click();
      await page.getByRole("button", { name: /api key/i }).click();
      await expect(page.getByRole("dialog", { name: "agent key" })).not.toContainText(agentKey);
      await expect(page.getByRole("dialog", { name: "agent key" })).toContainText(/key issued/);
      await page.getByRole("dialog", { name: "agent key" }).getByRole("button", { name: "Close" }).click();
      await expect(page.getByTestId("agent-liveness")).toHaveAttribute("data-liveness", "never");
    });

    await test.step("the agent syncs; the page fills in without a reload", async () => {
      // A client with no session: the key is all the agent has.
      const agent = await request.newContext({ baseURL });
      const res = await agent.put("/api/v1/agent/sync", {
        headers: { Authorization: `Bearer ${agentKey}` },
        data: SNAPSHOT,
      });
      expect(res.status()).toBe(200);
      await agent.dispose();

      await expect(page.getByTestId("agent-liveness")).toHaveAttribute("data-liveness", "live", { timeout: 40_000 });
      await expect(page.getByTestId("agent-headline")).toHaveText("blocked on 1 question · M2 · task");
      await expect(page.getByTestId("agent-questions")).toContainText("Which PLC vendor first?");
      await expect(page.getByTestId("agent-strip")).toContainText("1 of 4 tasks done");
    });

    await test.step("workstreams in roadmap order; the open one shows its columns", async () => {
      const rows = page.locator("[data-workstream]");
      await expect(rows).toHaveCount(3);
      await expect(rows.nth(0)).toHaveAttribute("data-workstream", "M1");
      await expect(rows.nth(1)).toHaveAttribute("data-open", "true");
      await expect(rows.nth(0)).toHaveAttribute("data-open", "false");

      const open = rows.nth(1);
      await expect(open.locator('[data-agent-column="in_progress"] [data-agent-card="M2.T1"]')).toContainText("reopened");
      await expect(open.locator('[data-agent-column="verification"] [data-agent-card="M2.T2"]')).toBeVisible();
      await expect(open.locator('[data-agent-column="done"] [data-agent-card="M2.T3"]')).toBeVisible();
      await expect(open.locator('[data-agent-column="planned"] [data-agent-card="M2.T4"]')).toBeVisible();
      // Nothing to create or drag here.
      await expect(page.getByRole("button", { name: /new task|add task/i })).toHaveCount(0);
    });

    await test.step("an agent task opens read-only, comments still open", async () => {
      await page.locator('[data-agent-card="M2.T1"]').click();
      await expect(page).toHaveURL(new RegExp(`/tasks/${key}-1$`));
      await expect(page.getByTestId("agent-task-banner")).toContainText("M2.T1");
      await expect(page.getByRole("button", { name: "Rename" })).toHaveCount(0);
      await expect(page.getByRole("button", { name: /delete/i })).toHaveCount(0);
    });

    await test.step("the team's board has none of it", async () => {
      await page.goto(`/projects/${key}`);
      await expect(page.getByRole("link", { name: /agent workstreams/i })).toBeVisible();
      await expect(page.locator("[data-task-card]")).toHaveCount(0);
    });
  });
});
