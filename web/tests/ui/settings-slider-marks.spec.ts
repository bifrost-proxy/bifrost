import { expect, test } from "@playwright/test";

test("performance slider marks fit narrow windows and retain the desktop scale", async ({
  page,
}) => {
  await page.goto("/_bifrost/settings?tab=performance");
  const panel = page.getByTestId("settings-performance-tab");
  const tracks = panel.locator(".ant-slider");
  await expect(tracks).toHaveCount(7);
  await expect(
    panel
      .getByTestId("settings-performance-breakpoint-timeout")
      .locator(".ant-slider-mark-text")
      .first(),
  ).toBeVisible();
  await page.evaluate(() => document.fonts.ready);
  for (const width of [1280, 430, 360, 600, 760, 900, 1280]) {
    await page.setViewportSize({ width, height: 830 });
    const metrics = await tracks.evaluateAll((sliders) =>
      sliders.map((slider) => {
        const all = Array.from(
          slider.querySelectorAll(".ant-slider-mark-text"),
        );
        const boxes = all
          .filter((m) => m.getClientRects().length > 0)
          .map((m) => m.getBoundingClientRect());
        const value = slider
          .closest(".ant-row")!
          .lastElementChild!.getBoundingClientRect();
        return {
          count: all.length,
          visible: boxes.length,
          endpoints: Boolean(
            all.at(0)?.getClientRects().length &&
              all.at(-1)?.getClientRects().length,
          ),
          fits: boxes.every(
            (b, i) =>
              b.left >= 0 &&
              b.right <= innerWidth &&
              (!i || boxes[i - 1].right <= b.left) &&
              (b.bottom <= value.top ||
                b.top >= value.bottom ||
                b.right <= value.left ||
                b.left >= value.right),
          ),
        };
      }),
    );
    for (const [index, track] of metrics.entries()) {
      const context = `${width}px slider ${index + 1}`;
      expect(track.endpoints, context).toBe(true);
      expect(track.fits, context).toBe(true);
      if (width >= 900) expect(track.visible, context).toBe(track.count);
    }
    if (width === 430) {
      await panel.getByTestId("settings-performance-super-mode").focus();
      await page.keyboard.press("Tab");
      await expect(tracks.first().getByRole("slider")).toBeFocused();
    }
  }
});
