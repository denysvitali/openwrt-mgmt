import { create } from "@bufbuild/protobuf";
import {
  FirmwareStatusSchema,
  FirmwareStep,
} from "../../gen/openwrt_mgmt/agent/v1/agent_pb";
import {
  AgentUpdate,
  ConfigState,
  EventKind,
  OpeningKind,
  Role,
  SwitchState,
} from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import {
  NetworkSchema,
  SiteSettingsSchema,
} from "../../gen/openwrt_mgmt/settings/v1/settings_pb";
import { expect, test } from "./fixture";

const PAGES = [
  ["routers", "Routers"],
  ["clients", "Clients"],
  ["sites", "Sites"],
  ["sites/1", "Office"],
  ["sites/1/wifi", "Office"],
  ["sites/1/networks", "Office"],
  ["sites/1/addresses", "Office"],
  ["sites/1/settings", "Office"],
  ["activity", "Activity"],
  ["settings", "Settings"],
  ["routers/10", "gateway"],
  ["routers/10/network", "gateway"],
  ["routers/10/wifi", "gateway"],
  ["routers/10/clients", "gateway"],
  ["routers/10/switches", "gateway"],
  ["routers/10/firewall", "gateway"],
  ["routers/10/dhcp", "gateway"],
  ["routers/10/tailscale", "gateway"],
  ["routers/10/wireguard", "gateway"],
  ["routers/10/system", "gateway"],
  ["routers/10/history", "gateway"],
] as const;

test("every page opens and fits on the screen", async ({ page }) => {
  await page.goto("/");
  for (const [view, title] of PAGES) {
    await page.goto(`/#${view}`);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText(title);
    // Empty at first, then with what it looks like.
    await expect(
      page.locator(
        "main [role=status]:is(:empty, :has(.mantine-Skeleton-root))",
      ),
    ).toHaveCount(0);
    const tooWide = await page.evaluate(
      () => document.documentElement.scrollWidth - innerWidth,
    );
    expect(tooWide, view).toBeLessThanOrEqual(0);
    // It interrupts screen readers, so nothing that is always there may be one.
    await expect(page.getByRole("alert")).toHaveCount(0);
    // Screen readers would only say what they are.
    for (const role of ["button", "link", "tab", "textbox", "switch"] as const)
      await expect(page.getByRole(role, { name: /^$/ })).toHaveCount(0);
  }
});

test("a login leads to where the link points", async ({ page, server }) => {
  server.loggedIn = false;
  await page.goto("/#routers/11");
  await page.getByRole("textbox", { name: "Password" }).fill("secret");
  await page.getByRole("button", { name: "Log in" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(
    "ap-upstairs",
  );
});

test("the main navigation, a filter and the way back", async ({
  page,
  server,
}) => {
  await page.goto("/");
  await expect(page.locator("tbody tr")).toHaveCount(3);
  // Three are easy to find without it.
  await expect(page.getByPlaceholder("Search routers")).toHaveCount(0);
  for (const id of [21n, 22n, 23n])
    server.devices.push({ ...server.devices[0], id, hostname: `shop-${id}` });
  await page.reload();
  await expect(page.locator("tbody tr")).toHaveCount(6);
  await page.getByPlaceholder("Search routers").fill("garden");
  await expect(page.locator("tbody tr")).toHaveCount(1);
  await page.getByRole("link", { name: "ap-garden" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("ap-garden");
  // Where the keyboard and screen readers go on.
  await expect(page.getByRole("main")).toBeFocused();
  await page.goBack();
  // A phone turns the table into a list, but it stays one for screen readers.
  await expect(page.getByRole("row", { name: /Seen/ })).toHaveCount(1);
  await expect(
    page.getByRole("rowheader", { name: "ap-garden" }),
  ).toBeVisible();
  await page.getByRole("link", { name: "Clients" }).click();
  await page.getByRole("button", { name: "printer" }).click();
  await expect(page.getByRole("dialog")).toContainText("02:00:00:aa:bb:02");
  // Its entry comes a moment later, and nobody is as fast as this test.
  await page.waitForFunction(() => history.state === "dialog");
  await page.goBack();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Clients");
});

test("a site shows what is behind which port", async ({ page }) => {
  await page.goto("/#sites/1");
  const items = page.getByRole("listitem");
  await expect(items.filter({ hasText: /^gateway/ })).toContainText(
    "Internet on wan",
  );
  await expect(items.filter({ hasText: /^lan1/ })).toHaveText(
    /ap-upstairs.*1 Gbit\/s.*Wi-Fi.*laptop/,
  );
  await expect(items.filter({ hasText: /^lan2/ })).toContainText("printer");
  await expect(items.filter({ hasText: /^ap-garden/ })).toContainText(
    "Offline",
  );
});

test("sites are connected with a switch each", async ({ page, server }) => {
  await page.goto("/#sites");
  await page.getByRole("button", { name: "Connect sites" }).click();
  const dialog = page.getByRole("dialog");
  for (const name of ["Office", "Warehouse"])
    await dialog.getByRole("switch", { name }).check({ force: true });
  await dialog.getByLabel("10.2.9.0/24 (lab)").check();
  await dialog.getByLabel("Auth key", { exact: true }).fill("tskey-auth-x");
  await dialog.getByRole("button", { name: "Save and review" }).click();
  await expect(dialog).toContainText("Review changes: Connected sites");
  expect(server.connected).toEqual([
    "10.1.0.0/24",
    "10.2.0.0/24",
    "10.2.9.0/24",
  ]);
  await dialog.getByRole("button", { name: "Close" }).first().click();
  await expect(page.getByRole("main")).toContainText("Approve 10.1.0.0/24");
  await expect(page.getByRole("main")).toContainText("Office: Offline");
});

test("a router leads to its LuCI", async ({ page, server }) => {
  const links = page.getByRole("menuitem", { name: "Open LuCI" });
  const open = () => page.getByRole("button", { name: "More" }).click();
  await page.goto("/#routers/10");
  await open();
  await expect(links).toHaveCount(2);
  await expect(links.first()).toHaveAttribute("href", "https://192.168.1.1/");
  await expect(links.last()).toHaveAttribute("href", "https://100.64.0.7/");

  // The site or an admin does not insist on HTTPS.
  if (server.detail.report) server.detail.report.config = [];
  await page.reload();
  await open();
  await expect(links.first()).toHaveAttribute("href", "http://192.168.1.1/");

  // It cannot be reached either.
  await page.goto("/#routers/12");
  await open();
  await expect(links).toHaveCount(0);
});

test("the search finds everything, with the keyboard too", async ({ page }) => {
  await page.goto("/#settings");
  const field = page.getByRole("combobox", { name: "Search" });
  await page.getByRole("button", { name: "Search", exact: true }).click();
  // However it is written.
  await field.fill("0200.00AA.BB02");
  await page.getByRole("option", { name: "printer" }).click();
  await expect(field).toHaveCount(0);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Clients");
  await expect(page.locator("tbody tr")).toHaveCount(1);

  await page.keyboard.press("Control+k");
  await expect(field).toBeFocused();
  await page.keyboard.type("upst");
  // The search closes with it, and nobody is as fast as this test.
  await page.evaluate(() =>
    addEventListener("hashchange", () =>
      setTimeout(() => document.body.classList.add("changed")),
    ),
  );
  await page.keyboard.press("Enter");
  await expect(page.locator("body.changed")).toBeVisible();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(
    "ap-upstairs",
  );

  await page.keyboard.press("Control+k");
  await expect(field).toBeFocused();
  await page.keyboard.type("a");
  await field.fill("nothing like this");
  await expect(page.getByText("Nothing found")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(field).toHaveCount(0);
});

test("a new Wi-Fi network is reviewed and applied", async ({
  page,
  server,
}) => {
  await page.goto("/#sites/1");
  await page.getByRole("tab", { name: "Wi-Fi" }).click();
  await page.getByRole("button", { name: "Add Wi-Fi" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Name (SSID)").fill("Guests");
  await dialog.getByRole("textbox", { name: "Password" }).fill("correct horse");
  // What was typed is only thrown away on purpose.
  await page.keyboard.press("Escape");
  await dialog.getByRole("button", { name: "Keep editing" }).click();
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("button", { name: "Edit Guests" })).toBeVisible();
  expect(server.settings.wifi[0]?.password).toBe("correct horse");

  await page.getByRole("button", { name: "Review changes" }).click();
  await expect(dialog.getByText("Adds a Wi-Fi network")).toHaveCount(3);
  await dialog.getByRole("button", { name: "Apply to 3" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByText("Changes wait for")).toHaveCount(0);
});

test("a new site is set up", async ({ page, server }) => {
  await page.goto("/#sites/2");
  await expect(page.getByRole("button", { name: "Add router" })).toBeVisible();
  await page.goto("/#sites");
  await page.getByRole("button", { name: "Add router to Warehouse" }).click();
  await page.getByRole("button", { name: "Create token" }).click();
  await expect(page.getByText("Waiting for the router")).toBeVisible();
  server.devices.push({
    ...server.devices[0],
    id: 13n,
    siteId: 2n,
    site: "Warehouse",
    hostname: "OpenWrt",
    approved: false,
  });
  await page.getByRole("button", { name: "Approve OpenWrt" }).click();
  await expect(page.getByText("You are all set")).toBeVisible();
  await page
    .getByRole("dialog")
    .getByRole("link", { name: "Warehouse", exact: true })
    .click();
  await expect(page.getByRole("dialog")).toHaveCount(0);

  await expect(page.getByText("OpenWrt looks like a gateway")).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Import from OpenWrt" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "New Wi-Fi" }).click();
  await page.getByLabel("Name (SSID)").fill("Warehouse");
  await page.getByRole("textbox", { name: "Password" }).fill("correct horse");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Set up this site")).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Review changes" }),
  ).toBeVisible();
});

test("a device is paused at night", async ({ page, server }) => {
  await page.goto("/#clients");
  await page.getByText("laptop").first().click();
  await page.getByRole("button", { name: "Pause or block" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("switch", { name: "Only at certain times" }).check();
  await dialog.getByRole("button", { name: "Add other times" }).click();
  await expect(dialog.getByLabel("To, the next day")).toHaveCount(2);
  await dialog
    .getByRole("button", { name: "Remove these times" })
    .last()
    .click();
  await dialog.getByRole("checkbox", { name: "Friday" }).check();
  await dialog.getByLabel("From").fill("20:30");
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog).toHaveCount(0);
  expect(server.settings.paused[0]?.hours).toMatchObject([
    { days: [1, 2, 3, 4, 5, 7], start: 20 * 60 + 30, end: 6 * 60 },
  ]);
  // The dialog takes its entry out of the history a moment later.
  await expect(async () => {
    await page.goto("/#sites/1/wifi");
    const times = page.getByText("20:30 to 06:00").first();
    await expect(times).toBeVisible({ timeout: 1000 });
  }).toPass();
});

test("a person gets a password of their own", async ({ page, server }) => {
  server.settings.networks = [
    create(NetworkSchema, { id: 7, name: "Cameras", vlan: 30 }),
  ];
  await page.goto("/#sites/1/wifi");
  await page.getByRole("button", { name: "Add Wi-Fi" }).first().click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Name (SSID)").fill("Home");
  await dialog.getByRole("textbox", { name: "Password" }).fill("correct horse");
  await dialog
    .getByLabel("Security")
    .selectOption("WPA2 only, for old devices or several passwords");
  await dialog.getByRole("button", { name: "Add a password" }).click();
  await dialog.getByRole("textbox", { name: "For", exact: true }).fill("Anna");
  await dialog
    .getByRole("textbox", { name: "Password of Anna" })
    .fill("battery staple");
  const network = dialog.getByLabel("Network for Anna");
  await expect(network.locator("option:checked")).toHaveText(
    "That of the Wi-Fi (LAN)",
  );
  await network.selectOption("Cameras");
  await expect(dialog.getByText("simulated radios")).toBeVisible();
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog).toHaveCount(0);
  expect(server.settings.wifi[0]?.passwords).toMatchObject([
    { name: "Anna", password: "battery staple", mac: "", network: 7 },
  ]);
  await expect(page.getByText("2 passwords").first()).toBeVisible();
});

test("better channels are saved for the radios that were chosen", async ({
  page,
  server,
}) => {
  await page.goto("/#sites/1/wifi");
  await page.getByRole("button", { name: "Plan channels" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Look for networks" }).click();
  await expect(dialog.getByRole("row", { name: "ap-upstairs" })).toContainText(
    "Routers are connected through it",
  );
  await dialog.getByLabel("Use channel 100 on gateway, 5 GHz").uncheck();
  await dialog.getByRole("button", { name: "Save 1 channel" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Review changes" }),
  ).toBeVisible();
  expect(server.detail.settings?.radios).toMatchObject([
    { name: "radio0", channel: "11" },
  ]);
});

test("a person only gets access to one site", async ({ page, server }) => {
  await page.goto("/#settings");
  await page.getByRole("button", { name: "Allow someone" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Email address").fill("ann@example.com");
  await dialog.getByRole("radio", { name: "Only some sites" }).check();
  await dialog.getByRole("button", { name: "Allow" }).click();
  await expect(dialog).toContainText("at least one site");
  await dialog.getByLabel("Role at Warehouse").selectOption("Editor");
  await dialog.getByRole("button", { name: "Allow" }).click();
  await expect(dialog).toHaveCount(0);
  expect(server.members[0]).toMatchObject({
    role: Role.UNSPECIFIED,
    sites: [{ siteId: 2n, role: Role.EDITOR }],
  });

  // And back to all of them.
  await page.getByRole("button", { name: "ann@example.com" }).click();
  await expect(dialog.getByLabel("Role at Warehouse")).toHaveValue(
    String(Role.EDITOR),
  );
  await dialog.getByRole("radio", { name: "Viewer" }).check();
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog).toHaveCount(0);
  expect(server.members[0]).toMatchObject({ role: Role.VIEWER, sites: [] });
});

test("someone with some sites only sees what they can use", async ({
  page,
  server,
}) => {
  server.role = Role.UNSPECIFIED;
  server.roles = [
    { siteId: 1n, role: Role.VIEWER },
    { siteId: 2n, role: Role.EDITOR },
  ];
  await page.goto("/#sites");
  const visible = (name: string) => page.getByRole("button", { name });
  await expect(visible("Add router to Warehouse")).toBeVisible();
  await expect(visible("Add router to Office")).toHaveCount(0);
  for (const name of ["Add site", "Connect sites", "Add blueprint"])
    await expect(visible(name)).toHaveCount(0);
  await expect(page.getByRole("link", { name: "Settings" })).toHaveCount(0);
  await page.goto("/#sites/1/wifi");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Office");
  await expect(page.getByText("No Wi-Fi yet")).toBeVisible();
  await expect(visible("Add Wi-Fi")).toBeHidden();
  await page.goto("/#sites/2/wifi");
  await expect(visible("Add Wi-Fi").first()).toBeVisible();
  await page.goto("/#sites/2/settings");
  await visible("Edit site").click();
  await expect(page.getByRole("dialog")).toContainText("Country");
  await expect(visible("Remove site")).toHaveCount(0);
  await page.goto("/#clients");
  await visible("printer").click();
  await expect(page.getByRole("dialog")).toContainText("02:00:00:aa:bb:02");
  await expect(visible("Pause or block")).toHaveCount(0);
});

test("only who sees all sites shares networks with the tailnet", async ({
  page,
  server,
}) => {
  const labels = ["Networks to offer", "Reach networks that others offer"];
  const site = server.devices[0]?.siteId ?? 0n;
  for (const whole of [true, false]) {
    server.role = whole ? Role.EDITOR : Role.UNSPECIFIED;
    server.roles = whole ? [] : [{ siteId: site, role: Role.EDITOR }];
    server.detail.settings = {
      tailscale: { advertiseRoutes: ["192.168.1.0/24"], acceptRoutes: true },
    };
    await page.goto("/#routers");
    await page.reload();
    await page.goto(`/#routers/${server.devices[0]?.id}/tailscale`);
    await page.getByRole("button", { name: "Edit", exact: true }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog.getByLabel("Name in the tailnet")).toBeEnabled();
    for (const label of labels)
      await expect(dialog.getByLabel(label).first()).toBeEnabled({
        enabled: whole,
      });
    await expect(
      dialog.getByRole("button", { name: "Leave the tailnet" }),
    ).toHaveCount(whole ? 1 : 0);
  }
});

test("a router that only allows monitoring is no problem", async ({
  page,
  server,
}) => {
  const why = "This router only allows monitoring, as its OpenWrt is old.";
  const [gateway, monitored] = server.devices;
  if (!gateway || !monitored) throw new Error("There are three");
  server.devices = [gateway, monitored];
  server.settings = create(SiteSettingsSchema, { wifi: [{ ssid: "Home" }] });
  gateway.config = ConfigState.CHANGED;
  monitored.config = ConfigState.ONLY_MONITORED;
  monitored.configMessage = why;
  await page.goto("/#routers");
  const row = page.locator("tbody tr", { hasText: "ap-upstairs" });
  await expect(row).toContainText("Monitoring only");
  await expect(page.locator(".change-bar")).toContainText("for 1 router");

  // The others get the changes, and it says who does not.
  await page.getByRole("button", { name: "Review changes" }).click();
  const dialog = page.getByRole("dialog");
  const note = "ap-upstairs only allows monitoring, so it does not get this.";
  await expect(dialog).toContainText(note);
  await expect(dialog.getByRole("alert")).toHaveCount(0);
  await dialog.getByRole("button", { name: "Apply to 1" }).click();
  await expect(dialog).toHaveCount(0);
  // Closing it goes one step back a moment later, see `back.ts`.
  await page.waitForFunction(() => history.state !== "dialog");
  await page.goto("/#sites/1/wifi");
  await expect(page.getByText(note)).toBeVisible();
  await expect(page.getByText("All online")).toBeVisible();
  await page.goto("/#routers/11/wifi");
  await expect(page.getByText(why)).toContainText("such as Wi-Fi");
  gateway.config = ConfigState.BLOCKED;
  await page.goto("/#sites/1");
  await page.reload();
  await expect(page.getByText("1 not configured")).toBeVisible();
});

test("a router that is gone only shows what counts", async ({
  page,
  server,
}) => {
  const [gateway, , gone] = server.devices;
  if (!gateway || !gone) throw new Error("There are three");
  const busy = {
    config: ConfigState.QUEUED,
    agentUpdate: AgentUpdate.AVAILABLE,
    openings: [{ kind: OpeningKind.RISKY, text: "SSH" }],
    vulnerable: true,
    openwrtRelease: "25.12.5",
  };
  Object.assign(gateway, busy);
  Object.assign(gone, busy, { openwrtUpgrade: "25.12.7", openwrtSilent: true });
  await page.goto("/#routers");
  const row = (name: string) => page.locator("tbody tr", { hasText: name });
  const also = ["Waiting to apply", "Agent update", "Open to the internet"];
  await expect(row("ap-garden")).toContainText("Did not come back");
  for (const text of also) {
    await expect(row("ap-garden")).not.toContainText(text);
    await expect(row("gateway")).toContainText(text);
  }
  const hole = { name: "has a security hole" };
  await expect(row("ap-garden").getByRole("button", hole)).toHaveCount(0);
  await expect(row("gateway").getByRole("button", hole)).toHaveCount(1);
  // Without that, what waits for it says why nothing happens.
  gone.openwrtUpgrade = "";
  await page.reload();
  await expect(row("ap-garden")).toContainText("Waiting to apply");
  await expect(row("ap-garden")).not.toContainText("Agent update");
});

test("OpenWrt is not upgraded where that is known to go wrong", async ({
  page,
  server,
}) => {
  server.detail.report = {
    ...server.detail.report,
    firmware: create(FirmwareStatusSchema, {
      step: FirmwareStep.READY,
      version: "25.12.7",
    }),
  };
  await page.goto("/#routers/10/system");
  await expect(page.getByRole("button", { name: "Upgrade" })).toBeEnabled();
  server.detail.openwrtProblem = "It keeps its programs on a disk";
  await page.reload();
  await expect(page.getByText("programs on a disk")).toBeVisible();
  await expect(page.getByRole("button", { name: "Upgrade" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: /^Look/ })).toHaveCount(0);
});

test("a switch, its ports and what changed", async ({ page, server }) => {
  server.switches = { found: [{ address: "10.1.0.2", mac: "cc:2d:e0:0:0:1" }] };
  await page.goto("/#routers/10/switches");
  await page.getByRole("button", { name: "Add 10.1.0.2" }).click();
  await expect(page.getByLabel("Address")).toHaveValue("10.1.0.2");
  await page.getByLabel("Password").first().fill("secret");
  await page.getByRole("button", { name: "Add", exact: true }).last().click();
  await expect(page.getByText("Waiting for the router")).toBeVisible();

  const port = (number: number, more = {}) => ({
    number,
    name: `Port${number}`,
    defaultVlan: 30,
    vlans: [1, 30],
    ...more,
  });
  server.switches = {
    switches: [
      {
        id: 9n,
        address: "10.1.0.2",
        state: SwitchState.ONLINE,
        name: "sw-1",
        model: "CSS326-24G-2S+",
        version: "2.20",
        mac: "cc:2d:e0:00:00:01",
        uptimeSecs: 90000n,
        temperature: 62,
        ports: [
          ...Array.from({ length: 24 }, (_, i) => port(i + 1)),
          port(25, {
            name: "Uplink",
            up: true,
            speed: 10000,
            leadsTo: ["sw-2 (10.1.1.2)"],
            receivedPerSec: 125000,
            clients: [{ mac: "02:00:00:00:00:07", name: "elsewhere" }],
          }),
          port(26, {
            up: true,
            clients: [
              { mac: "02:00:00:00:00:08", name: "nas", vlan: 30 },
              { mac: "02:00:00:00:00:09", vlan: 30 },
            ],
          }),
        ],
        vlans: [{ id: 30, ports: [1, 2, 3, 25] }],
        warnings: ["Port 3 puts devices into VLAN 20, but is not a member."],
      },
    ],
  };
  await page.reload();
  await page.getByRole("button", { name: "sw-1" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByText("Port 3 puts devices")).toBeVisible();
  await expect(dialog.getByText("10 Gbit/s")).toBeVisible();
  await expect(dialog.getByText("sw-2 (10.1.1.2)")).toBeVisible();
  await expect(dialog.getByText("1–3, 25")).toBeVisible();
  await expect(dialog.getByText("+ VLAN 50: ports 26")).toBeVisible();
  await expect(dialog.getByText("nas")).toBeVisible();
  await expect(dialog.getByText("02:00:00:00:00:09")).toBeVisible();
  await expect(dialog.getByText("elsewhere")).toHaveCount(0);
  await expect(dialog.getByText("Port 7")).toHaveCount(0);
  await dialog.getByRole("button", { name: "Show all 26 ports" }).click();
  await expect(dialog.getByText("Port 7")).toBeVisible();
  const tooWide = await dialog.evaluate((d) => d.scrollWidth - d.clientWidth);
  expect(tooWide).toBeLessThanOrEqual(0);
  await dialog.getByRole("button", { name: "Edit" }).click();
  await expect(page.getByLabel("Address")).toHaveValue("10.1.0.2");
});

test("switches are on the map, and devices say where they are", async ({
  page,
  server,
}) => {
  const [gateway, ap] = server.devices;
  if (!gateway || !ap) throw new Error("There are three");
  gateway.openings = [
    { kind: OpeningKind.RISKY, text: "Lets 192.168.9.0/24 reach the router" },
  ];
  gateway.networkInFront = "192.168.9.0/24";
  ap.channelOverlap = "Channel 7 reaches into channel 6 of gateway";
  server.switchLinks = [
    { id: 7n, name: "sw-0", deviceId: 10n, parentId: 10n, parentPort: "lan1" },
    {
      id: 8n,
      name: "sw-1",
      deviceId: 10n,
      parentId: 10n,
      parentSwitchId: 7n,
      parentPort: "25",
      speed: 10000,
    },
  ];
  server.links = [
    { deviceId: 10n, uplink: "wan" },
    {
      deviceId: 11n,
      parentId: 10n,
      parentPort: "lan1",
      switchId: 8n,
      switchPort: 3,
    },
  ];
  const printer = server.clients[1];
  if (printer)
    Object.assign(printer, { switchId: 7n, switchName: "sw-0", switchPort: 2 });
  await page.goto("/#sites/1");
  const below = (name: string) =>
    page.locator(".tree li", { has: page.getByText(name, { exact: true }) });
  // Each is inside of the one before.
  await expect(below("gateway").first()).toContainText("sw-0");
  await expect(below("sw-0").last()).toContainText("Port 25");
  await expect(below("sw-0").last()).toContainText("Port 2printer");
  await expect(below("sw-1").last()).toContainText("Port 3");
  await expect(below("sw-1").last()).toContainText("ap-upstairs");
  await expect(below("sw-1").last()).not.toContainText("printer");
  await expect(page.locator(".tree").getByText("ap-upstairs")).toHaveCount(1);
  // However deep it is.
  for (const part of await page.locator(".tree .mantine-Badge-root").all())
    expect(
      await part.evaluate((e) => e.scrollWidth - e.clientWidth),
    ).toBeLessThanOrEqual(0);

  await page.goto("/#clients");
  await expect(page.getByText("Cable, sw-0, port 2")).toBeVisible();
  await page.goto("/#routers/10/firewall");
  await expect(page.getByText("Open to the network in front")).toBeVisible();
  await expect(
    page.getByText("everything in 192.168.9.0/24 can"),
  ).toBeVisible();
  await page.goto("/#routers/11/wifi");
  await expect(page.getByText(ap.channelOverlap)).toBeVisible();
});

test("many updates of the agent are one line", async ({ page, server }) => {
  const update = (id: bigint, from: number) => ({
    id,
    at: 1790000000n + id,
    kind: EventKind.UPDATED,
    deviceId: 10n,
    siteId: 1n,
    name: "gateway",
    detail: `0.6.0.${from} → 0.6.0.${from + 1}`,
  });
  server.events = { events: [update(3n, 3), update(2n, 2), update(1n, 1)] };
  await page.goto("/#activity");
  await expect(page.getByText("0.6.0.1 → 0.6.0.4, in 3 steps")).toBeVisible();
  await expect(page.getByText("Agent updated")).toHaveCount(1);
});

test("a switch has charts of its ports", async ({ page, server }) => {
  const now = Math.floor(Date.now() / 1000);
  const at = Array.from({ length: 200 }, (_, i) =>
    BigInt(now - (200 - i) * 360),
  );
  const series = (name: string, port: number, way: string, value: number) => ({
    name,
    attributes: {
      "network.interface.name": String(port),
      "network.io.direction": way,
    },
    at,
    value: at.map((_, i) => value * (1 + Math.sin(i / 9))),
  });
  const io = "system.network.io";
  server.switchMetrics = {
    step: 360,
    series: [
      series(io, 2, "receive", 9e4),
      series(io, 2, "transmit", 5e5),
      series(io, 25, "receive", 4e6),
      series(io, 25, "transmit", 2e5),
      series("system.network.errors", 25, "receive", 0),
      { name: "hw.temperature", at, value: at.map(() => 62) },
    ],
  };
  const ports = [
    { number: 2, name: "Printer", up: true, speed: 100 },
    { number: 25, name: "Uplink", up: true, speed: 10000 },
  ];
  server.switches = {
    switches: [
      {
        id: 9n,
        address: "10.1.0.2",
        state: SwitchState.ONLINE,
        name: "sw-1",
        readAt: BigInt(now),
        ports,
      },
    ],
  };
  await page.goto("/#routers/10/switches");
  await page.getByRole("button", { name: "sw-1" }).click();
  const dialog = page.getByRole("dialog");
  // The busiest one comes first.
  await expect(dialog.getByLabel("Port", { exact: true })).toHaveValue("25");
  await expect(dialog.getByText("Broken packets on 25 · Uplink")).toBeVisible();
  await dialog.getByLabel("Port", { exact: true }).selectOption("2 · Printer");
  await expect(dialog.getByText("Broken packets on 2 · Printer")).toBeVisible();
  await expect(dialog.getByText("Busiest ports")).toBeVisible();
  await expect(dialog.getByText("Temperature")).toBeVisible();
  const tooWide = await dialog.evaluate((d) => d.scrollWidth - d.clientWidth);
  expect(tooWide).toBeLessThanOrEqual(0);
});
