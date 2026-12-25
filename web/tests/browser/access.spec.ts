import type { Page } from "playwright/test";
import {
  EventKind,
  RolloutState,
} from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import { expect, test } from "./fixture";

/** Keeps what screen readers are told, as it is only there for a while. */
const listen = (page: Page) =>
  page.addInitScript(() => {
    const said: string[] = [];
    Object.assign(window, { said });
    new MutationObserver(() => {
      const text = document.querySelector("[data-announcer]")?.textContent;
      if (text && text !== said.at(-1)) said.push(text);
    }).observe(document, {
      childList: true,
      characterData: true,
      subtree: true,
    });
  });
const said = (page: Page) =>
  page.evaluate(() => (window as unknown as { said: string[] }).said);

/** Whether the keyboard goes on inside of this, and not at the top of the page. */
const hasFocus = (page: Page, selector: string) =>
  expect(page.locator(`${selector}:focus, ${selector} :focus`)).toHaveCount(1);

test("a router is added with the keyboard", async ({ page, server }) => {
  await listen(page);
  await page.goto("/#routers");
  const add = page.getByRole("button", { name: "Add router" });
  await add.press("Enter");
  const dialog = page.getByRole("dialog", { name: /Add router/ });
  await dialog.getByLabel("Site").focus();
  await page.keyboard.press("O");
  await expect(dialog.getByLabel("Site")).toHaveValue("1");
  await dialog.getByRole("button", { name: "Create token" }).press("Enter");
  await expect(dialog.getByRole("status")).toHaveText(
    "Waiting for the router…",
  );
  server.devices.push({
    ...server.devices[0],
    id: 13n,
    hostname: "new-one",
    approved: false,
  });
  await dialog.getByRole("button", { name: "Approve new-one" }).press("Enter");
  await expect(dialog.getByRole("status")).toContainText("You are all set");
  // The button is gone.
  await hasFocus(page, "[role=dialog]");
  await expect.poll(() => said(page)).toContain("new-one is approved");
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(add).toBeFocused();
});

test("a Wi-Fi is changed, applied and removed with the keyboard", async ({
  page,
}) => {
  await listen(page);
  await page.goto("/#sites/1/wifi");
  await expect(page).toHaveTitle("Wi-Fi · Office · openwrt-mgmt");
  await page.getByRole("button", { name: "Add Wi-Fi" }).press("Enter");
  const dialog = page.getByRole("dialog");
  // Or screen readers read the whole form at once.
  await expect(dialog).toHaveAccessibleDescription("");
  const name = dialog.getByLabel("Name (SSID)");
  await name.focus();
  await page.keyboard.type("Home");
  await page.keyboard.press("Escape");
  await expect(dialog.getByRole("alert")).toHaveText("Discard changes?");
  await expect(
    dialog.getByRole("button", { name: "Keep editing" }),
  ).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(name).toBeFocused();
  await dialog.getByRole("textbox", { name: "Password" }).focus();
  await page.keyboard.type("correct horse");
  await page.keyboard.press("Enter");
  await expect(dialog).toHaveCount(0);
  await expect.poll(() => said(page)).toContain("Done: Save");

  await page.getByRole("button", { name: "Review changes" }).press("Enter");
  await dialog.getByRole("button", { name: "Apply to 3" }).press("Enter");
  await expect(dialog).toHaveCount(0);
  await expect.poll(() => said(page)).toContain("Applying to 3 routers");
  // The bar with the button that opened it is gone.
  await hasFocus(page, "main");

  const edit = page.getByRole("button", { name: "Edit Home" });
  await edit.press("Enter");
  await dialog.getByRole("button", { name: "Close" }).press("Enter");
  await expect(edit).toBeFocused();
  await edit.press("Enter");
  await dialog.getByRole("button", { name: "Remove" }).press("Enter");
  await expect(edit).toHaveCount(0);
  await hasFocus(page, "main");
});

test("a busy page takes the focus from nobody in a dialog", async ({
  page,
}) => {
  // Mantine moves the focus into a dialog with timers, which are late then.
  await page.addInitScript(() => {
    const { setTimeout } = window;
    const late = (run: () => void, ms = 0) => setTimeout(run, ms || 500);
    Object.assign(window, { setTimeout: late });
  });
  const wait = () => page.waitForTimeout(700);
  await page.goto("/#sites/1/wifi");
  const add = page.getByRole("button", { name: "Add Wi-Fi" });
  const dialog = page.getByRole("dialog");
  const name = dialog.getByLabel("Name (SSID)");
  const keep = dialog.getByRole("button", { name: "Keep editing" });

  await add.press("Enter");
  await name.focus();
  await wait();
  await expect(name).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  await add.press("Enter");
  await name.focus();
  await page.keyboard.type("Home");
  await page.keyboard.press("Escape");
  await expect(keep).toBeFocused();
  await wait();
  await expect(keep).toBeFocused();

  // Without anyone in it, the focus still gets there.
  await page.keyboard.press("Enter");
  await dialog.getByRole("button", { name: "Cancel" }).press("Enter");
  await expect(dialog).toHaveCount(0);
  await add.press("Enter");
  await expect(dialog.getByRole("button", { name: "Close" })).toBeFocused();
});

test("the arrows only move between tabs until one is chosen", async ({
  page,
}) => {
  await page.goto("/#sites/1");
  const tab = (name: string) => page.getByRole("tab", { name });
  await tab("Overview").focus();
  const vertical = await page
    .getByRole("tablist")
    .getAttribute("aria-orientation");
  await page.keyboard.press(
    vertical === "vertical" ? "ArrowDown" : "ArrowRight",
  );
  await expect(tab("Wi-Fi")).toBeFocused();
  await expect(tab("Overview")).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("Enter");
  await expect(page).toHaveTitle(/^Wi-Fi · /);
  await expect(tab("Wi-Fi")).toBeFocused();
});

test("a chart is read without seeing it", async ({ page, server }) => {
  const step = 300;
  // The table has a row for each hour, so not right after a full one.
  const now = new Date(2026, 5, 15, 12, 30).getTime() / 1000;
  await page.clock.setFixedTime(now * 1000);
  const at = [4, 3, 2, 1, 0].map((n) => BigInt(now - n * step));
  server.metrics = {
    step,
    series: ["gateway", "dns"].map((target, i) => ({
      name: "ping.time.average",
      attributes: { "ping.target": target },
      at,
      value: [0.01, 0.02, 0.03, 0.04, 0.05].map((v) => v * (i + 1)),
    })),
  };
  server.outages = {
    outages: [
      {
        deviceId: 10n,
        startedAt: BigInt(now - 7200),
        endedAt: BigInt(now - 5400),
      },
    ],
  };
  server.events = {
    events: [{ id: 1n, at: at[1], kind: EventKind.RESTARTED, deviceId: 10n }],
  };
  await page.goto("/#routers/10");
  const chart = page.getByRole("figure", { name: "Delay", exact: true });
  const values = chart.getByRole("slider", { name: "Delay" });
  await expect(values).toHaveAccessibleDescription(
    "Gateway: 30 ms on average, from 10 ms to 50 ms. DNS server: 60 ms on average, from 20 ms to 100 ms",
  );
  const text = (value: RegExp) =>
    expect(values).toHaveAttribute("aria-valuetext", value);
  await values.press("ArrowLeft");
  await text(/Gateway 40 ms, DNS server 80 ms$/);
  await values.press("Home");
  await text(/Gateway 10 ms, DNS server 20 ms$/);

  const toggle = page.getByRole("button", { name: "Show as tables" });
  await toggle.press("Enter");
  await expect(toggle).toHaveAttribute("aria-pressed", "true");
  await expect(values).toHaveCount(0);
  await expect(chart.getByRole("row", { name: /50 ms/ })).toHaveCount(1);
  await expect(chart.getByRole("cell", { name: /Away/ })).not.toHaveCount(0);
  await expect(
    chart.getByRole("cell", { name: /Router restarted/ }),
  ).toHaveCount(1);
  // It stays like that.
  await page.reload();
  await expect(chart.getByRole("table")).toBeVisible();
});

test("time that runs out is not announced again and again", async ({
  page,
  server,
}) => {
  await page.clock.install();
  await listen(page);
  const rollout = { state: RolloutState.TRIAL, first: 10n, revision: 1n };
  const left = (secondsLeft: number) => {
    Object.assign(server.devices[0] ?? {}, {
      rollout: { ...rollout, secondsLeft },
    });
  };
  left(600);
  await page.goto("/#sites/1");
  await expect(page.getByText("goes back in 10 min")).toBeVisible();
  await page.clock.runFor(1000);
  const before = await said(page);
  expect(before).toEqual(["The last change goes back soon"]);
  left(540);
  await page.clock.runFor(6000);
  await expect(page.getByText("goes back in 9 min")).toBeVisible();
  await page.clock.runFor(1000);
  expect(await said(page)).toEqual(before);
});

test("nothing covers the page at 400%", async ({ page, server }) => {
  await page.setViewportSize({ width: 320, height: 200 });
  for (const d of server.devices) d.config = 1;
  await page.goto("/#clients");
  // Fails if a bar is in the way wherever it is scrolled to.
  await page.getByRole("button", { name: "laptop" }).click();
  await page.getByRole("button", { name: "Pause or block" }).click();
  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await page.getByRole("button", { name: "Review changes" }).click();
  await expect(page.getByRole("dialog")).toBeVisible();
});

test("the keyboard skips the navigation", async ({ page }) => {
  await page.goto("/#routers");
  const skip = page.getByRole("button", { name: "Skip to content" });
  await skip.press("Enter");
  await expect(page.getByRole("main")).toBeFocused();
  await expect(page).toHaveURL(/#routers$/);
});
