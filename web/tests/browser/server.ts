import {
  create,
  type DescMessage,
  fromBinary,
  type MessageInitShape,
  toBinary,
} from "@bufbuild/protobuf";
import type { Page } from "playwright/test";
import { Https } from "../../gen/openwrt_mgmt/agent/v1/agent_pb";
import * as P from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as S from "../../gen/openwrt_mgmt/settings/v1/settings_pb";

type Device = MessageInitShape<typeof P.DeviceSchema> & { id: bigint };

const router = (id: bigint, hostname: string, more = {}): Device => ({
  id,
  hostname,
  siteId: 1n,
  site: "Office",
  approved: true,
  online: true,
  secondsSinceSeen: 5,
  fingerprint: `ab12cd34ef56ab${id}`,
  model: "GL.iNet GL-MT6000",
  openwrtRelease: "25.12.7",
  openwrtTarget: "mediatek/filogic",
  agentVersion: "0.5.0",
  summary: {
    uptimeSecs: 9e5,
    load: 0.2,
    cpu: 0.13,
    memoryUsed: 5e7,
    memoryTotal: 1.2e8,
    wifiClients: 1,
    receivedPerSec: 2e5,
    sentPerSec: 3e4,
  },
  ...more,
});

/** What the tests can look at and change. */
const start = () => ({
  loggedIn: true,
  role: P.Role.ADMIN,
  /** Set for someone who may only see these. */
  roles: [] as MessageInitShape<typeof P.SiteRoleSchema>[],
  members: [] as MessageInitShape<typeof P.MemberSchema>[],
  sites: [
    { id: 1n, name: "Office" },
    { id: 2n, name: "Warehouse" },
  ],
  devices: [
    router(10n, "gateway"),
    router(11n, "ap-upstairs", { accessPoint: true }),
    router(12n, "ap-garden", {
      accessPoint: true,
      online: false,
      secondsSinceSeen: 7000,
      summary: undefined,
    }),
  ],
  clients: [
    {
      siteId: 1n,
      mac: "02:00:00:aa:bb:01",
      name: "laptop",
      addresses: ["192.168.1.20"],
      network: "LAN",
      deviceId: 11n,
      wifi: { ssid: "Office", frequencyMhz: 5180, signalDbm: -50 },
    },
    {
      siteId: 1n,
      mac: "02:00:00:aa:bb:02",
      name: "printer",
      addresses: ["192.168.1.21"],
      network: "LAN",
      deviceId: 10n,
      port: "lan2",
    },
  ] as MessageInitShape<typeof P.ClientSchema>[],
  links: [
    { deviceId: 10n, uplink: "wan" },
    { deviceId: 11n, parentId: 10n, parentPort: "lan1", speed: 1000 },
  ] as MessageInitShape<typeof P.RouterLinkSchema>[],
  switchLinks: [] as MessageInitShape<typeof P.SwitchLinkSchema>[],
  /** Networks that sites offer to each other. */
  connected: [] as string[],
  /** A plan is there right after someone asks for it. */
  channels: {} as MessageInitShape<typeof P.ChannelPlanSchema>,
  metrics: {} as MessageInitShape<typeof P.MetricsSchema>,
  outages: {} as MessageInitShape<typeof P.OutagesSchema>,
  switchMetrics: {} as MessageInitShape<typeof P.MetricsSchema>,
  switches: {} as MessageInitShape<typeof P.SwitchesSchema>,
  events: {} as MessageInitShape<typeof P.EventsSchema>,
  settings: create(S.SiteSettingsSchema, { country: "CH" }),
  detail: {
    settings: {},
    fullControl: true,
    networks: [{ id: 0, name: "LAN", interface: "lan" }],
    report: {
      https: Https.ON,
      interfaces: [{ name: "lan", addresses: ["192.168.1.1/24"] }],
      tailscale: { state: "Running", addresses: ["100.64.0.7", "fd7a::7"] },
      config: [
        {
          name: "uhttpd",
          sections: [
            {
              name: "main",
              type: "uhttpd",
              options: [
                {
                  name: "redirect_https",
                  value: { case: "scalar", value: "1" },
                },
              ],
            },
          ],
        },
      ],
    },
  } as MessageInitShape<typeof P.DeviceDetailSchema>,
});
export type State = ReturnType<typeof start>;

/** Answers the page in place of the server, from memory. */
export async function serve(page: Page): Promise<State> {
  const state = start();
  await page.route("**/api/**", (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname.replace("/api/", "");
    const body = new Uint8Array(request.postDataBuffer() ?? []);
    const on = (method: string, pattern: RegExp) =>
      request.method() === method ? pattern.exec(path) : null;
    const answer = <T extends DescMessage>(
      schema: T,
      message: MessageInitShape<T>,
    ) =>
      route.fulfill({
        body: Buffer.from(toBinary(schema, create(schema, message))),
      });
    const refuse = (status: number, body: string) =>
      route.fulfill({ status, body, contentType: "text/plain" });
    const done = () => route.fulfill({ status: 204 });
    const device = (id?: string) =>
      state.devices.find((d) => String(d.id) === id);

    if (on("GET", /^session$/))
      return answer(P.SessionSchema, {
        method: P.LoginMethod.PASSWORD,
        user: state.loggedIn ? "admin" : "",
        orgs: state.loggedIn
          ? [{ id: 1n, name: "Home", role: state.role, sites: state.roles }]
          : [],
      });
    if (on("POST", /^login$/)) {
      state.loggedIn = true;
      return done();
    }
    if (!state.loggedIn) return refuse(401, "Log in first");

    if (on("GET", /^overview$/))
      return answer(P.OverviewSchema, {
        devices: state.devices,
        sites: state.sites,
        latestAgent: "0.5.0",
      });
    if (on("GET", /^clients$/))
      return answer(P.ClientsSchema, {
        clients: state.clients,
        links: state.links,
        switches: state.switchLinks,
      });
    if (on("GET", /^connections$/))
      return answer(P.ConnectionsSchema, {
        sites: state.sites.map(({ id, name }) => {
          const offers = [
            { network: `10.${id}.0.0/24`, name: "lan" },
            { network: `10.${id}.9.0/24`, name: "lab" },
          ].map((o) => ({
            ...o,
            offered: state.connected.includes(o.network),
          }));
          const connected = offers.some((o) => o.offered);
          const waitsFor = connected && id === 1n ? "Approve 10.1.0.0/24" : "";
          const { length } = state.connected;
          const reaches =
            connected && length > 2
              ? [{ site: 3n - id, problem: id === 2n ? "Offline" : "" }]
              : [];
          return {
            reaches,
            id,
            name,
            deviceId: 10n,
            isNew: !connected,
            offers,
            connected,
            waitsFor,
          };
        }),
      });
    if (on("PUT", /^connections$/)) {
      const { sites } = fromBinary(P.ConnectSitesRequestSchema, body);
      state.connected = sites.flatMap((s) => s.networks);
      for (const d of state.devices) d.config = P.ConfigState.CHANGED;
      return done();
    }
    if (on("POST", /^sites$/)) {
      const { name } = fromBinary(P.AddSiteRequestSchema, body);
      state.sites.push({ id: BigInt(state.sites.length + 1), name });
      return done();
    }
    if (on("POST", /^sites\/\d+\/token$/))
      return answer(P.EnrollmentTokenSchema, {
        token: "secret",
        url: "https://localhost",
      });
    let match = on("GET", /^sites\/(\d+)$/);
    if (match)
      return answer(P.SiteDetailSchema, {
        name: state.sites.find((s) => String(s.id) === match?.[1])?.name,
        settings: state.settings,
        version: 1n,
      });
    if (on("PUT", /^sites\/\d+$/)) {
      const { settings } = fromBinary(P.SaveSiteRequestSchema, body);
      if (settings) state.settings = settings;
      // Those without an id are new.
      for (const [i, w] of state.settings.wifi.entries()) w.id ||= i + 1;
      for (const d of state.devices) d.config = P.ConfigState.CHANGED;
      return done();
    }
    if (on("GET", /^(sites\/\d+|connections)\/preview$/))
      return answer(P.PreviewSchema, {
        changes: state.devices.flatMap(
          (d): MessageInitShape<typeof P.PlannedChangeSchema>[] => {
            if (d.config === P.ConfigState.ONLY_MONITORED)
              return [
                {
                  deviceId: d.id,
                  name: d.hostname,
                  problem: d.configMessage,
                  onlyMonitored: true,
                },
              ];
            if (d.config !== P.ConfigState.CHANGED) return [];
            return [
              {
                deviceId: d.id,
                name: d.hostname,
                online: d.online,
                fingerprint: d.fingerprint,
                digest: new Uint8Array([1]),
                diff: [{ added: true, text: "wireless.x=wifi-iface" }],
                summary: ["Adds a Wi-Fi network"],
              },
            ];
          },
        ),
      });
    if (on("POST", /^apply$/)) {
      for (const { deviceId } of fromBinary(P.ApplyRequestSchema, body).items) {
        const applied = device(String(deviceId));
        if (applied) applied.config = P.ConfigState.UNSPECIFIED;
      }
      return done();
    }
    if (on("GET", /^sites\/\d+\/channels$/))
      return answer(P.ChannelPlanSchema, state.channels);
    if (on("POST", /^sites\/\d+\/channels$/)) {
      const radio = { deviceId: 10n, radio: "radio0", channel: 1, others: 4 };
      state.channels = {
        finishedAt: 1790000000n,
        radios: [
          { ...radio, band: S.Band.BAND_2G, bestChannel: 11, bestOthers: 1 },
          {
            ...radio,
            radio: "radio1",
            band: S.Band.BAND_5G,
            channel: 36,
            bestChannel: 100,
            radar: true,
          },
          {
            ...radio,
            deviceId: 11n,
            bestChannel: 1,
            band: S.Band.BAND_2G,
            problem: "Routers are connected through it",
          },
        ],
      };
      return done();
    }
    match = on("PUT", /^devices\/(\d+)\/settings$/);
    if (match) {
      state.detail.settings = fromBinary(S.DeviceSettingsSchema, body);
      const saved = device(match[1]);
      if (saved) saved.config = P.ConfigState.CHANGED;
      return done();
    }
    match = on("POST", /^devices\/(\d+)\/approve$/);
    if (match) {
      const approved = device(match[1]);
      if (approved) approved.approved = true;
      return done();
    }
    match = on("GET", /^devices\/(\d+)$/);
    if (match)
      return device(match[1])
        ? answer(P.DeviceDetailSchema, state.detail)
        : refuse(404, "This router does not exist");
    if (on("GET", /\/switches$/))
      return answer(P.SwitchesSchema, state.switches);
    if (on("POST", /\/switches$/)) {
      const { address } = fromBinary(P.SaveSwitchRequestSchema, body);
      state.switches = {
        switches: [...(state.switches.switches ?? []), { id: 9n, address }],
      };
      return done();
    }
    if (on("GET", /\/switches\/\d+\/metrics\/\d+$/))
      return answer(P.MetricsSchema, state.switchMetrics);
    if (on("GET", /\/switches\/\d+\/changes$/))
      return answer(P.SwitchChangesSchema, {
        changes: [
          {
            at: 1790000000n,
            lines: [
              { text: "VLAN 50: ports 25, 26" },
              { added: true, text: "VLAN 50: ports 26" },
            ],
          },
          { at: 1780000000n },
        ],
      });
    if (on("GET", /\/import$/)) return answer(P.ImportSchema, {});
    if (on("GET", /metrics\/\d+$/))
      return answer(P.MetricsSchema, state.metrics);
    if (on("GET", /outages\/\d+$/))
      return answer(P.OutagesSchema, state.outages);
    if (on("GET", /^events$|\/events$/))
      return answer(P.EventsSchema, state.events);
    if (on("GET", /\/daily$/))
      return answer(P.DailySchema, {
        days: [
          { day: "2026-12-01", receivedBytes: 5000000000n, sentBytes: 9n },
        ],
      });
    if (on("GET", /^tokens$/)) return answer(P.TokensSchema, {});
    if (on("GET", /^members$/))
      return answer(P.MembersSchema, { members: state.members });
    if (on("PUT", /^members$/)) {
      const saved = fromBinary(P.SaveMemberRequestSchema, body);
      state.members = [{ id: 5n, ...saved, $typeName: undefined }];
      return done();
    }
    if (on("GET", /^keys$/)) return answer(P.ApiKeysSchema, {});
    if (on("GET", /^webhook$/)) return answer(P.WebhookSchema, {});
    // A test that needs more has to add it here.
    return refuse(501, `Not in the tests: ${request.method()} ${path}`);
  });
  return state;
}
