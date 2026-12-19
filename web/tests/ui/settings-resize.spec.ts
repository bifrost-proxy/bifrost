import { expect, test } from "@playwright/test";

test("resizing after switching from Proxy keeps drafts without grid update errors", async ({
  page,
}) => {
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.setViewportSize({ width: 1440, height: 920 });
  await page.goto("/_bifrost/settings?tab=proxy");
  const draft = page.getByPlaceholder(/10\.0\.0\.0\/8/).first();
  await draft.fill("192.0.2.42");
  await page.getByRole("tab", { name: /Performance/ }).click();
  const mode = page.getByTestId("settings-process-effective");
  await expect(mode).toBeVisible();
  for (const width of [430, 1440, 430, 1440]) {
    await page.setViewportSize({ width, height: 830 });
    await page.evaluate(
      () =>
        new Promise<void>((done) =>
          requestAnimationFrame(() => requestAnimationFrame(() => done())),
        ),
    );
    await mode.scrollIntoViewIfNeeded();
    await expect(mode).toBeInViewport();
  }
  await page.getByRole("tab", { name: /Proxy/ }).click();
  await expect(draft).toHaveValue("192.0.2.42");
  expect(errors).toEqual([]);
});
