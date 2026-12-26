import {
  create,
  type DescMessage,
  fromBinary,
  type MessageInitShape,
  type MessageShape,
  toBinary,
} from "@bufbuild/protobuf";
import { SystemLogSchema } from "../gen/openwrt_mgmt/agent/v1/agent_pb";
import {
  AddBlueprintRequestSchema,
  AddSiteRequestSchema,
  AddTokenRequestSchema,
  ApiKeysSchema,
  ApplyRequestSchema,
  BlueprintDetailSchema,
  BlueprintSchema,
  ChannelPlanSchema,
  ClientsSchema,
  ConnectionsSchema,
  ConnectSitesRequestSchema,
  CopySettingsRequestSchema,
  CreateApiKeyRequestSchema,
  CreatedApiKeySchema,
  DailySchema,
  DeviceDetailSchema,
  EnrollmentTokenSchema,
  EventsSchema,
  FollowRequestSchema,
  ImportRequestSchema,
  ImportSchema,
  InstallOpenwrtRequestSchema,
  JoinBlueprintRequestSchema,
  LoginRequestSchema,
  LogoutRequestSchema,
  MembersSchema,
  MetricsSchema,
  NeighborhoodSchema,
  NewPlaceSchema,
  OutagesSchema,
  OverviewSchema,
  PreviewSchema,
  RemoveMemberRequestSchema,
  RestoreRequestSchema,
  RevisionDetailSchema,
  type Role,
  SavedWebhookSchema,
  SaveMemberRequestSchema,
  SaveOrgRequestSchema,
  SaveSiteRequestSchema,
  SaveSwitchRequestSchema,
  SaveWebhookRequestSchema,
  SessionSchema,
  SiteDetailSchema,
  SwitchChangesSchema,
  SwitchesSchema,
  TokensSchema,
  TrafficSchema,
  WebhookSchema,
  WindowSchema,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import {
  DeviceSettingsSchema,
  type WebhookFormat,
} from "../gen/openwrt_mgmt/settings/v1/settings_pb";

export class LoggedOut extends Error {}

/** The organization all requests are about. */
let org = 0n;
export function chooseOrg(id: bigint) {
  org = id;
}

/** The one that was there when the page was opened. */
let build: string | null = null;
/** Whether the server has a newer portal than this one. */
export let outdated = false;

async function send(
  method: string,
  path: string,
  body?: Uint8Array,
  seconds = 20,
) {
  const response = await fetch(`/api/${path}`, {
    method,
    headers: org ? { org: String(org) } : {},
    body: body as BodyInit | undefined,
    signal: AbortSignal.timeout(seconds * 1000),
  }).catch(() => {
    throw new Error("Cannot reach the server");
  });
  const current = response.headers.get("portal-build");
  build ??= current;
  outdated = current !== null && current !== build;
  if (response.ok) return response;
  // A reverse proxy answers with a whole page.
  const isText = response.headers.get("content-type")?.startsWith("text/plain");
  const text = isText
    ? await response.text()
    : `The server answered with error ${response.status}`;
  throw response.status === 401 ? new LoggedOut(text) : new Error(text);
}

async function read<S extends DescMessage>(
  schema: S,
  response: Response,
): Promise<MessageShape<S>> {
  return fromBinary(schema, new Uint8Array(await response.arrayBuffer()));
}

export const login = (password: string) =>
  send(
    "POST",
    "login",
    toBinary(LoginRequestSchema, create(LoginRequestSchema, { password })),
  );

export const overview = async () =>
  read(OverviewSchema, await send("GET", "overview"));

export const clients = async () =>
  read(ClientsSchema, await send("GET", "clients"));

export const approve = (device: bigint) =>
  send("POST", `devices/${device}/approve`);

export const remove = (device: bigint) => send("DELETE", `devices/${device}`);

/** Those that the router reads. */
export const switches = async (device: bigint) =>
  read(SwitchesSchema, await send("GET", `devices/${device}/switches`));

export const switchChanges = async (device: bigint, id: bigint) =>
  read(
    SwitchChangesSchema,
    await send("GET", `devices/${device}/switches/${id}/changes`),
  );

export const switchMetrics = async (
  device: bigint,
  id: bigint,
  hours: number,
) =>
  read(
    MetricsSchema,
    await send("GET", `devices/${device}/switches/${id}/metrics/${hours}`),
  );

/** Adds one without an id. An empty password stays as it is. */
export const saveSwitch = (
  device: bigint,
  id: bigint | undefined,
  request: { address: string; password: string },
) =>
  send(
    id ? "PUT" : "POST",
    `devices/${device}/switches${id ? `/${id}` : ""}`,
    toBinary(SaveSwitchRequestSchema, create(SaveSwitchRequestSchema, request)),
  );

export const removeSwitch = (device: bigint, id: bigint) =>
  send("DELETE", `devices/${device}/switches/${id}`);

export const addSite = (name: string) =>
  send(
    "POST",
    "sites",
    toBinary(AddSiteRequestSchema, create(AddSiteRequestSchema, { name })),
  );

/** For one router within the next hour, or for several with a name and limits. */
export const addToken = async (
  site: bigint,
  limits: { name?: string; days?: number; maxRouters?: number } = {},
) =>
  read(
    EnrollmentTokenSchema,
    await send(
      "POST",
      `sites/${site}/token`,
      toBinary(AddTokenRequestSchema, create(AddTokenRequestSchema, limits)),
    ),
  );

export const tokens = async () =>
  read(TokensSchema, await send("GET", "tokens"));

export const removeToken = (id: bigint) => send("DELETE", `tokens/${id}`);

export const site = async (id: bigint) =>
  read(SiteDetailSchema, await send("GET", `sites/${id}`));

const save = (
  path: string,
  { name, settings, version }: MessageShape<typeof SiteDetailSchema>,
) =>
  send(
    "PUT",
    path,
    toBinary(
      SaveSiteRequestSchema,
      create(SaveSiteRequestSchema, { name, settings, version }),
    ),
  );

export const saveSite = (
  id: bigint,
  detail: MessageShape<typeof SiteDetailSchema>,
) => save(`sites/${id}`, detail);

export const blueprint = async (id: bigint) =>
  read(BlueprintDetailSchema, await send("GET", `blueprints/${id}`));

/** Also changes all sites that follow it. */
export const saveBlueprint = (
  id: bigint,
  detail: MessageShape<typeof SiteDetailSchema>,
) => save(`blueprints/${id}`, detail);

/** Starts with what the site has, or empty for 0. */
export const addBlueprint = async (name: string, fromSite: bigint) =>
  read(
    BlueprintSchema,
    await send(
      "POST",
      "blueprints",
      toBinary(
        AddBlueprintRequestSchema,
        create(AddBlueprintRequestSchema, { name, fromSite }),
      ),
    ),
  );

export const removeBlueprint = (id: bigint) =>
  send("DELETE", `blueprints/${id}`);

export const joinBlueprint = (site: bigint, blueprint: bigint) =>
  send(
    "PUT",
    `sites/${site}/blueprint`,
    toBinary(
      JoinBlueprintRequestSchema,
      create(JoinBlueprintRequestSchema, { blueprint }),
    ),
  );

export const leaveBlueprint = (site: bigint) =>
  send("DELETE", `sites/${site}/blueprint`);

/** Makes these items of the site as they are in its blueprint. */
export const follow = (site: bigint, items: number[]) =>
  send(
    "POST",
    `sites/${site}/blueprint`,
    toBinary(FollowRequestSchema, create(FollowRequestSchema, { items })),
  );

/** Adds what the site lacks. */
export const copySettings = (site: bigint, from: bigint) =>
  send(
    "POST",
    `sites/${site}/copy`,
    toBinary(
      CopySettingsRequestSchema,
      create(CopySettingsRequestSchema, { from }),
    ),
  );

export const removeSite = (id: bigint) => send("DELETE", `sites/${id}`);

export const connections = async () =>
  read(ConnectionsSchema, await send("GET", "connections"));

/** Only the settings, `connections` can then be reviewed. */
export const connect = (
  request: MessageInitShape<typeof ConnectSitesRequestSchema>,
) =>
  send(
    "PUT",
    "connections",
    toBinary(
      ConnectSitesRequestSchema,
      create(ConnectSitesRequestSchema, request),
    ),
  );

/** `of` is a site such as "sites/1", a blueprint for all its sites, or "connections". */
export const preview = async (of: string) =>
  read(PreviewSchema, await send("GET", `${of}/preview`));

export const apply = (
  items: { deviceId: bigint; digest: Uint8Array; overwrite: boolean }[],
  undoMinutes: number,
  /** At once without a time in Unix time, or the window of each site. */
  start: { startsAt?: bigint; inWindow?: boolean },
) =>
  send(
    "POST",
    "apply",
    toBinary(
      ApplyRequestSchema,
      create(ApplyRequestSchema, { items, undoMinutes, ...start }),
    ),
  );

export const device = async (id: bigint) =>
  read(DeviceDetailSchema, await send("GET", `devices/${id}`));

export const saveDevice = (
  id: bigint,
  settings: MessageShape<typeof DeviceSettingsSchema>,
) =>
  send(
    "PUT",
    `devices/${id}/settings`,
    toBinary(DeviceSettingsSchema, settings),
  );

/** What the router has that could belong to its site. */
export const importable = async (device: bigint) =>
  read(ImportSchema, await send("GET", `devices/${device}/import`));

export const importToSite = (device: bigint, keys: string[]) =>
  send(
    "POST",
    `devices/${device}/import`,
    toBinary(ImportRequestSchema, create(ImportRequestSchema, { keys })),
  );

export const cancel = (device: bigint) =>
  send("POST", `devices/${device}/cancel`);

/** Decides about the last change, for all routers that were changed with this one. */
export const decide = (
  device: bigint,
  revision: bigint,
  what: "start" | "continue" | "keep" | "undo",
) => send("POST", `devices/${device}/revisions/${revision}/${what}`);

/** What a router would not take along to another place, a router or a site. */
export const newPlace = async (
  device: bigint,
  how: "replace" | "move",
  target: bigint,
) =>
  read(NewPlaceSchema, await send("GET", `devices/${device}/${how}/${target}`));

export const take = (device: bigint, how: "replace" | "move", target: bigint) =>
  send("POST", `devices/${device}/${how}/${target}`);

export const revision = async (device: bigint, number: bigint) =>
  read(
    RevisionDetailSchema,
    await send("GET", `devices/${device}/revisions/${number}`),
  );

export const restore = (device: bigint, number: bigint, overwrite: boolean) =>
  send(
    "POST",
    `devices/${device}/revisions/${number}/restore`,
    toBinary(RestoreRequestSchema, create(RestoreRequestSchema, { overwrite })),
  );

export const updateAgent = (device: bigint) =>
  send("POST", `devices/${device}/update`);

export const restart = (device: bigint) =>
  send("POST", `devices/${device}/restart`);

/** Takes a client off the Wi-Fi of a router. */
export const disconnect = (device: bigint, mac: string) =>
  send("POST", `devices/${device}/clients/${mac}/disconnect`);

export const findOpenwrt = (device: bigint) =>
  send("POST", `devices/${device}/openwrt`);

export const installOpenwrt = (
  device: bigint,
  version: string,
  image: string,
) =>
  send(
    "POST",
    `devices/${device}/openwrt/install`,
    toBinary(
      InstallOpenwrtRequestSchema,
      create(InstallOpenwrtRequestSchema, { version, image }),
    ),
  );

export const systemLog = async (device: bigint) =>
  read(SystemLogSchema, await send("POST", `devices/${device}/log`));

export const scan = async (device: bigint) =>
  read(
    NeighborhoodSchema,
    // Radios take their time.
    await send("POST", `devices/${device}/scan`, undefined, 50),
  );

/** Which channels fit a site, if its routers looked for other networks lately. */
export const channelPlan = async (site: bigint) =>
  read(ChannelPlanSchema, await send("GET", `sites/${site}/channels`));

/** Has all of them look, one after the other. */
export const planChannels = (site: bigint) =>
  send("POST", `sites/${site}/channels`);

export const setAutoUpdate = (site: bigint, on: boolean) =>
  send(on ? "PUT" : "DELETE", `sites/${site}/auto-update`);

export const setRollingUpdates = (site: bigint, on: boolean) =>
  send(on ? "PUT" : "DELETE", `sites/${site}/rolling-updates`);

export const saveWindow = (
  site: bigint,
  window: MessageShape<typeof WindowSchema>,
) => send("PUT", `sites/${site}/window`, toBinary(WindowSchema, window));

export const removeWindow = (site: bigint) =>
  send("DELETE", `sites/${site}/window`);

export const metrics = async (device: bigint, hours: number) =>
  read(MetricsSchema, await send("GET", `devices/${device}/metrics/${hours}`));

/** Which Wi-Fi clients of a site used the most. */
export const traffic = async (site: bigint, hours: number) =>
  read(TrafficSchema, await send("GET", `sites/${site}/traffic/${hours}`));

/** `of` is a router or a site such as "sites/1", or empty for all routers. */
export const outages = async (of: string, hours: number) =>
  read(OutagesSchema, await send("GET", `${of && `${of}/`}outages/${hours}`));

/** `of` is a router or a site such as "sites/1". */
export const daily = async (of: string) =>
  read(DailySchema, await send("GET", `${of}/daily`));

/** `of` is a router such as "devices/1", or empty for everything. */
export const events = async (of: string, before?: bigint) =>
  read(
    EventsSchema,
    await send(
      "GET",
      `${of && `${of}/`}events${before === undefined ? "" : `?before=${before}`}`,
    ),
  );

export const clientMetrics = async (site: bigint, mac: string, hours: number) =>
  read(
    MetricsSchema,
    await send(
      "GET",
      `sites/${site}/clients/${encodeURIComponent(mac)}/metrics/${hours}`,
    ),
  );

export const session = async () =>
  read(SessionSchema, await send("GET", "session"));

/** Also everywhere else where this person is logged in, or everyone with the password. */
export const logout = (everywhere = false) =>
  send(
    "POST",
    "logout",
    toBinary(LogoutRequestSchema, create(LogoutRequestSchema, { everywhere })),
  );

export const members = async () =>
  read(MembersSchema, await send("GET", "members"));

export const saveMember = (
  request: MessageInitShape<typeof SaveMemberRequestSchema>,
) =>
  send(
    "PUT",
    "members",
    toBinary(SaveMemberRequestSchema, create(SaveMemberRequestSchema, request)),
  );

export const removeMember = (id: bigint, removeKeys: boolean) =>
  send(
    "DELETE",
    `members/${id}`,
    toBinary(
      RemoveMemberRequestSchema,
      create(RemoveMemberRequestSchema, { removeKeys }),
    ),
  );

export const keys = async () => read(ApiKeysSchema, await send("GET", "keys"));

export const addKey = async (
  name: string,
  role: Role,
  expiresInDays: number,
) => {
  const request = create(CreateApiKeyRequestSchema, {
    name,
    role,
    expiresInDays,
  });
  const body = toBinary(CreateApiKeyRequestSchema, request);
  return read(CreatedApiKeySchema, await send("POST", "keys", body));
};

export const removeKey = (id: bigint) => send("DELETE", `keys/${id}`);

export const webhook = async () =>
  read(WebhookSchema, await send("GET", "webhook"));

export const saveWebhook = async (format: WebhookFormat, url: string) => {
  const request = create(SaveWebhookRequestSchema, { format, url });
  const body = toBinary(SaveWebhookRequestSchema, request);
  return read(SavedWebhookSchema, await send("PUT", "webhook", body));
};

export const removeWebhook = () => send("DELETE", "webhook");

export const testWebhook = () =>
  // The other server may take its time.
  send("POST", "webhook/test", undefined, 25);

const orgBody = (name: string) =>
  toBinary(SaveOrgRequestSchema, create(SaveOrgRequestSchema, { name }));

export const addOrg = (name: string) => send("POST", "orgs", orgBody(name));

export const renameOrg = (id: bigint, name: string) =>
  send("PUT", `orgs/${id}`, orgBody(name));

export const removeOrg = (id: bigint) => send("DELETE", `orgs/${id}`);

export const removeInvitation = (id: bigint) =>
  send("DELETE", `invitations/${id}`);

export const answerInvitation = (id: bigint, accept: boolean) =>
  send(accept ? "POST" : "DELETE", `session/invitations/${id}`);
