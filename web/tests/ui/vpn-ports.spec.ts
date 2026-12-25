import { test, expect } from "@playwright/test";
import { createServer } from "node:net";
import { findFreePort } from "./helpers/test-env";

test("VPN ports reject collisions and keep edits on a failed rebind", async ({
  page,
}) => {
  let settings = {
    mode: "vpn",
    ports: {
      https_port: 8443,
      ss_port: 8388,
      trojan_port: 8444,
      hysteria2_port: 8445,
      tuic_port: 8446,
      wireguard_port: 51820,
    },
  };
  const real = process.env.BIFROST_UI_TEST_VPN === "1";
  if (!real) {
    await page.route("**/api/config/vpn", async (route) => {
      if (route.request().method() === "PUT") {
        const body = route.request().postDataJSON();
        expect(body.expected).toEqual(settings.ports);
        if (body.ports.https_port === occupiedPort)
          return route.fulfill({
            status: 409,
            json: { error: "Port occupied" },
          });
        settings = { ...settings, ports: body.ports };
      }
      return route.fulfill({ json: settings });
    });
  }
  const busy = createServer();
  await new Promise<void>((resolve) => busy.listen(0, "127.0.0.1", resolve));
  const addr = busy.address();
  if (!addr || typeof addr === "string") throw new Error("Missing port");
  const occupiedPort = addr.port;
  try {
    await page.goto("/_bifrost/settings");
    await page.getByRole("tab", { name: /Security & Access/ }).click();
    const card = page.getByTestId("vpn-ports");
    await expect(card.getByRole("spinbutton")).toHaveCount(6);
    const port = card.locator("#https_port");
    const apply = card.getByRole("button", { name: "Apply ports" });
    await port.fill(await card.locator("#ss_port").inputValue());
    await expect(apply).toBeDisabled();
    await port.fill(String(occupiedPort));
    await apply.click();
    await expect(card.getByText(/Could not apply ports/)).toBeVisible();
    await expect(port).toHaveValue(String(occupiedPort));
    await page.emulateMedia({ colorScheme: "dark" });
    const next = String(await findFreePort());
    await port.fill(next);
    await apply.click();
    await expect(page.getByText("Ports updated")).toBeVisible();
    await expect(apply).toBeDisabled();
    await page.reload();
    await page.getByRole("tab", { name: /Security & Access/ }).click();
    await expect(port).toHaveValue(next);
    if (real)
      await expect(
        page.getByTestId("settings-access-proxy-certificates"),
      ).toContainText(next);
  } finally {
    busy.close();
  }
});
