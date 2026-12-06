// F19 smoke: the team's board carries a chip for the project's agent — absent
// with no key, present once there is one — and the chip opens the
// three-section report.
//
// Pre-reqs: dev stack up (`just up`), SPRINTLY_OPEN_SIGNUP=true.

import { test, expect, request, type Page } from "@playwright/test";

function rand(): string {
  return Math.random().toString(36).slice(2, 8);
}

async function fill(page: Page, label: string, value: string) {
  await page.getByLabel(label, { exact: false }).fill(value);
}

test.describe("F19 agent chip and report smoke", () => {
  test("no key, no chip; with a key the chip opens the report", async ({ page, baseURL, context }) => {
    await context.grantPermissions(["clipboard-read", "clipboard-write"]);
    const handle = `e2e${rand()}`;
    const key = `AC${rand().slice(0, 3).toUpperCase()}`;

    await page.goto("/register");
    await fill(page, "Display name", "Chip Lead");
    await fill(page, "Handle", handle);
    await fill(page, "Email", `${handle}@sprintly.test`);
    await fill(page, "Password", "correct-horse-battery-staple");
    await page.getByRole("button", { name: /\$ git init account/ }).click();
    await expect(page).toHaveURL(/\/(me\/day)?$/);

    await page.goto("/projects");
    await page.getByRole("button", { name: /new project/i }).first().click();
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("Name").fill("Chip Demo");
    await dialog.getByLabel(/^Key/).fill(key);
    await dialog.getByRole("button", { name: /\$ git init project/ }).click();
    await expect(page).toHaveURL(new RegExp(`/projects/${key}$`));

    await test.step("a project without an agent has no chip", async () => {
      await expect(page.getByLabel("board scope")).toBeVisible();
      await expect(page.getByTestId("agent-chip")).toHaveCount(0);
    });

    await test.step("issue a key and sync as the agent", async () => {
      const issued = await page.request.post(`/api/v1/projects/${key}/agent/key`, {
        headers: { "X-CSRF-Token": await csrf(page) },
        data: {},
      });
      expect(issued.status()).toBe(201);
      const agentKey: string = (await issued.json()).key;

      const agent = await request.newContext({ baseURL });
      const res = await agent.put("/api/v1/agent/sync", {
        headers: { Authorization: `Bearer ${agentKey}` },
        data: {
          loop: { status: "running", milestone: "M2", stage: "task" },
          workstreams: [
            { ref: "M1", title: "Device registry", status: "done" },
            {
              ref: "M2",
              title: "Access management",
              status: "in_progress",
              tasks: [
                { ref: "M2.T1", title: "Implement authentication flow", state: "in_progress" },
                { ref: "M2.T2", title: "Update roles", state: "done" },
                { ref: "M2.T3", title: "Add access UI", state: "planned" },
              ],
            },
            { ref: "M3", title: "Live PLC data", status: "planned" },
          ],
        },
      });
      expect(res.status()).toBe(200);
      await agent.dispose();
    });

    await test.step("the chip says live and what the loop is doing", async () => {
      await page.reload();
      const chip = page.getByTestId("agent-chip");
      await expect(chip).toBeVisible();
      await expect(chip.getByTestId("agent-liveness")).toHaveAttribute("data-liveness", "live");
      await expect(chip).toContainText("running · M2 · task");
      // The team's board itself is still empty.
      await expect(page.locator("[data-task-card]")).toHaveCount(0);
    });

    await test.step("the report: three sections, copyable", async () => {
      await page.getByTestId("agent-chip").click();
      const panel = page.getByRole("dialog", { name: "agent report" });
      await panel.getByRole("button", { name: /\$ generate report/ }).click();
      const report = panel.getByTestId("agent-report");
      await expect(report.locator('[data-report-section="completed"]')).toContainText(
        "1 of 3 workstreams done. In M2 — Access management, 1 of 3 tasks are done: T2 Update roles.",
      );
      await expect(report.locator('[data-report-section="in_progress"]')).toContainText(
        "autoloop is running (task). In progress: T1 Implement authentication flow.",
      );
      await expect(report.locator('[data-report-section="remaining"]')).toContainText(
        "1 task planned in M2: T3 Add access UI. 1 workstream not started: M3 Live PLC data.",
      );

      await panel.getByRole("button", { name: /copy as markdown/ }).click();
      const md = await page.evaluate(() => navigator.clipboard.readText());
      expect(md).toContain("**Completed.** 1 of 3 workstreams done.");

      await panel.getByRole("link", { name: /agent workstreams/ }).click();
      await expect(page).toHaveURL(new RegExp(`/projects/${key}/workstreams$`));
    });
  });
});

async function csrf(page: Page): Promise<string> {
  const cookies = await page.context().cookies();
  return cookies.find((c) => c.name === "sprintly_csrf")?.value ?? "";
}
