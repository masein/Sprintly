// Project deletion: the API soft-deletes a project only when the confirmation
// is typed back, and a global admin can restore it. Archive and delete live
// behind the project's "…" menu; delete opens a dialog that wants the exact
// project name, or the word DELETE (QA report 7).
//
// Pre-reqs: dev stack up (`just up`) + `just seed` (demo@sprintly.local /
// sprintly is the seeded global admin), SPRINTLY_OPEN_SIGNUP=true.

import { test, expect, type Page } from "@playwright/test";

function rand(): string {
  return Math.random().toString(36).slice(2, 8);
}

async function fill(page: Page, label: string, value: string) {
  await page.getByLabel(label, { exact: false }).fill(value);
}

async function csrf(page: Page): Promise<string> {
  const cookies = await page.context().cookies();
  return cookies.find((c) => c.name === "sprintly_csrf")?.value ?? "";
}

test.describe("project deletion", () => {
  test("archive and delete from the menu; the API wants a confirmation; an admin can bring it back", async ({ page, browser }) => {
    const handle = `e2e${rand()}`;
    const key = `PD${rand().slice(0, 3).toUpperCase()}`;

    await page.goto("/register");
    await fill(page, "Display name", "Deleter");
    await fill(page, "Handle", handle);
    await fill(page, "Email", `${handle}@sprintly.test`);
    await fill(page, "Password", "correct-horse-battery-staple");
    await page.getByRole("button", { name: /\$ git init account/ }).click();
    await expect(page).toHaveURL(/\/(me\/day)?$/);

    await page.goto("/projects");
    await page.getByRole("button", { name: /new project/i }).first().click();
    const create = page.getByRole("dialog");
    await create.getByLabel("Name").fill("Doomed");
    await create.getByLabel(/^Key/).fill(key);
    await create.getByRole("button", { name: /\$ git init project/ }).click();
    await expect(page).toHaveURL(new RegExp(`/projects/${key}$`));
    await page.locator("[data-add-card-button]").first().click();
    await page.getByPlaceholder("card title").fill("survive the purge");
    await page.getByRole("button", { name: /^add$/ }).click();
    await expect(page.getByText("survive the purge")).toBeVisible();

    await test.step("archive and delete are behind the project's menu", async () => {
      await page.getByRole("button", { name: "Doomed — project actions" }).click();
      const menu = page.getByRole("menu");
      await expect(menu.getByRole("menuitem", { name: "Archive project" })).toBeVisible();
      await menu.getByRole("menuitem", { name: "Delete project" }).click();
      const dialog = page.getByRole("dialog", { name: "delete Doomed" });
      const confirm = dialog.getByRole("button", { name: /delete project/ });
      await expect(confirm).toBeDisabled();
      const field = dialog.getByLabel("type the project name or DELETE to confirm");
      await field.fill("doomed");
      await expect(confirm).toBeDisabled();
      await field.fill("Doomed");
      await expect(confirm).toBeEnabled();
      await field.fill("DELETE");
      await expect(confirm).toBeEnabled();
      // Not this time: the API step below does the deleting.
      await dialog.getByRole("button", { name: "cancel" }).click();
      await expect(dialog).toHaveCount(0);
    });

    await test.step("an archived project moves to its own section, and comes back", async () => {
      await page.getByRole("button", { name: "Doomed — project actions" }).click();
      await page.getByRole("menuitem", { name: "Archive project" }).click();
      await page.goto("/projects");
      const archived = page.getByRole("region", { name: "archived projects" });
      await expect(archived.getByText("Doomed")).toHaveCount(0);
      await archived.getByRole("button", { name: /archived projects/ }).click();
      await expect(archived.getByText("Doomed")).toBeVisible();
      await archived.getByRole("button", { name: "unarchive Doomed" }).click();
      await expect(page.getByRole("region", { name: "archived projects" })).toHaveCount(0);
      await expect(page.getByRole("link", { name: new RegExp(key) })).toBeVisible();
      await page.goto(`/projects/${key}`);
    });

    await test.step("the API deletes only with the confirmation typed back", async () => {
      const token = await csrf(page);
      const del = (confirm: string) =>
        page.request.fetch(`/api/v1/projects/${key}`, {
          method: "DELETE",
          data: { confirm },
          headers: { "X-CSRF-Token": token },
        });
      expect((await del(key.toLowerCase())).status()).toBe(400);
      const ok = await del(key);
      expect(ok.status(), await ok.text()).toBe(204);
      // Its tasks are gone with it.
      const res = await page.request.get(`/api/v1/tasks/${key}-1`);
      expect(res.status()).toBe(404);
      await page.goto("/projects");
      await expect(page.getByRole("link", { name: new RegExp(key) })).toHaveCount(0);
    });

    await test.step("an admin restores it", async () => {
      const ctx = await browser.newContext();
      const admin = await ctx.newPage();
      await admin.goto("/login");
      await fill(admin, "Email", "demo@sprintly.local");
      await fill(admin, "Password", "sprintly");
      await admin.getByRole("button", { name: /\$ ssh sprintly/ }).click();
      await expect(admin).toHaveURL(/\/(me\/day)?$/);
      await admin.goto("/admin");
      await admin.getByRole("button", { name: "projects", exact: true }).click();
      const tab = admin.getByRole("region", { name: "deleted projects" });
      await expect(tab.getByText(key, { exact: true })).toBeVisible();
      await tab.getByRole("button", { name: `restore ${key}` }).click();
      await expect(tab.getByText(`Restored ${key} with 1 task.`)).toBeVisible();
      await ctx.close();
    });

    await test.step("…and it's back for the lead, task and all", async () => {
      await page.goto(`/projects/${key}`);
      await expect(page.getByText("survive the purge")).toBeVisible();
    });
  });
});
