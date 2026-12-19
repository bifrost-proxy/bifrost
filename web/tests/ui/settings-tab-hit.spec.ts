import { expect, test } from "@playwright/test";

test("the active rule count leaves Performance clickable on narrow screens", async ({
  page,
}) => {
  await page.setViewportSize({ width: 760, height: 760 });
  await page.addInitScript(() => localStorage.removeItem("bifrost-locale"));
  await page.goto("/_bifrost/settings?tab=proxy");
  await expect(page.getByTestId("rules-dynamic-island-trigger")).toBeVisible();
  const tab = page.getByRole("tab", { name: /性能|Performance/ });
  await expect(tab).toBeVisible();
  await expect
    .poll(() =>
      tab.evaluate((el) => {
        const { x, y, width, height } = el.getBoundingClientRect();
        return el.contains(
          document.elementFromPoint(x + width / 2, y + height / 2),
        );
      }),
    )
    .toBe(true);
  await tab.click();
  await expect(page.getByTestId("settings-process-effective")).toBeVisible();
});
