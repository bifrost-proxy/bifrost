import { expect, test } from "@playwright/test";

test("keyboard navigation reaches Settings, Notifications, and Rules", async ({ page }) => {
  await page.goto("/_bifrost/traffic");
  const nav = page.getByTestId("app-sidebar-nav-scroll");
  const toolbox = nav.locator('[data-nav-label="Toolbox"]');
  const settings = nav.getByRole("button", { name: "Settings" });
  const notifications = page.getByTestId("app-sidebar-notifications");
  await toolbox.focus();
  await page.keyboard.press("Tab");
  await expect(settings).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(settings).toHaveAttribute("aria-current", "page");
  await expect(page).toHaveURL(/\/_bifrost\/settings/);
  await page.keyboard.press("Tab");
  await expect(notifications).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(notifications).toHaveAttribute("aria-current", "page");
  await expect(page).toHaveURL(/\/_bifrost\/notifications/);
  const rules = nav.getByRole("button", { name: "Rules" });
  await rules.focus();
  await page.keyboard.press("Space");
  await expect(page).toHaveURL(/\/_bifrost\/rules/);
  await expect(rules).toHaveAttribute("aria-current", "page");
});
