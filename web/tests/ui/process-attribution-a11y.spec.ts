import { expect, test } from "@playwright/test";

test("the default switch also describes the effective process mode and source", async ({
  page,
}) => {
  await page.goto("/_bifrost/settings?tab=performance");
  const control = page.getByTestId("settings-process-attribution");
  const status = page.getByTestId("settings-process-effective");
  await expect(status).toBeVisible();
  const effective = await status.innerText();
  await expect(status).toHaveRole("status");
  await expect(control).toHaveAccessibleDescription(
    [
      effective,
      await page.getByText(/enable:\/\/processInfo/).innerText(),
    ].join(" "),
  );
  await page.getByTestId("settings-performance-super-mode").focus();
  await page.keyboard.press("Shift+Tab");
  await expect(control).toBeFocused();
  expect(await control.evaluate((el) => el.matches(":focus-visible"))).toBe(
    true,
  );
});
