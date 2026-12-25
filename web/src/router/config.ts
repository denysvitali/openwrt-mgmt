import { create } from "@bufbuild/protobuf";
import {
  Https,
  type Option,
  OptionSchema,
  type Section,
} from "../../gen/openwrt_mgmt/agent/v1/agent_pb";
import type { DeviceDetail } from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import {
  Action,
  type DeviceSettings,
  type Edit,
  EditSchema,
} from "../../gen/openwrt_mgmt/settings/v1/settings_pb";

/** Values of UCI options. A missing one is not set. */
export type Values = Record<string, string[]>;

/** A section of the router's config, with the changes that were saved here. */
export type Entry = {
  key: string;
  package: string;
  type: string;
  /** Empty for sections without one. */
  name: string;
  /** What the router has. */
  section?: Section;
  edit?: Edit;
  /** With the changes. */
  values: Values;
  /** Set on the router, but we do not know the value. */
  hidden: string[];
  /** Belongs to the site, which decides about it. */
  fromSite: boolean;
  /** How the router differs from the changes. Lost: it has no such section. */
  state?: "new" | "changed" | "removed" | "lost";
};

const valuesOf = ({ value }: Option) =>
  value.case === "list"
    ? value.value.values
    : value.case === "scalar"
      ? [value.value]
      : [];

const read = (options: Option[]): Values =>
  Object.fromEntries(
    options.map((o) => [o.name, valuesOf(o)]).filter(([, v]) => v?.length),
  );

/** UCI has lists, and text with several words, for the same options. */
export const same = (a: string[] = [], b: string[] = []) =>
  a.join(" ") === b.join(" ");

const equal = (a: Uint8Array, b: Uint8Array) =>
  a.length > 0 && a.length === b.length && a.every((byte, i) => byte === b[i]);

/** What the server calls the sections it creates. `mgmt` is not one of them. */
const FROM_SITE =
  /^mg([bzflrdehianosp]?\d+|[wky]\d+_\w+|t[ziow]|v[zlior]?|vp\d+)$/;

const isAbout = (edit: Edit, section: Section) =>
  section.name
    ? edit.name === section.name
    : edit.type === section.type && equal(edit.origin, section.fingerprint);

/** All sections of a type, as they will be once the changes are applied. */
export function entries(
  { report, settings }: DeviceDetail,
  name: string,
  type: string,
): Entry[] {
  const sections = (
    name === "wireless"
      ? (report?.otherWifi ?? [])
      : (report?.config.find((p) => p.name === name)?.sections ?? [])
  ).filter((s) => s.type === type);
  const edits = (settings?.edits ?? []).filter(
    (e) => e.package === name && e.type === type,
  );
  const known = sections.map((section, i): Entry => {
    const edit = edits.find((e) => isAbout(e, section));
    const before = read(section.options);
    const removed = edit?.action === Action.REMOVE;
    const values = { ...before };
    let changed = false;
    for (const option of removed ? [] : (edit?.options ?? [])) {
      if (option.hidden) continue;
      const wanted = valuesOf(option);
      changed ||= !same(wanted, before[option.name]);
      if (wanted.length) values[option.name] = wanted;
      else delete values[option.name];
    }
    return {
      key: section.name || edit?.name || `#${i}`,
      package: name,
      type,
      name: section.name,
      section,
      edit,
      values,
      hidden: section.options.filter((o) => o.hidden).map((o) => o.name),
      fromSite: FROM_SITE.test(section.name),
      state: removed ? "removed" : changed ? "changed" : undefined,
    };
  });
  const missing = edits.filter(
    (e) => e.action !== Action.REMOVE && !sections.some((s) => isAbout(e, s)),
  );
  return [
    ...known,
    ...missing.map(
      (edit): Entry => ({
        key: edit.name,
        package: name,
        type,
        name: edit.name,
        edit,
        values: read(edit.options),
        hidden: edit.options.filter((o) => o.hidden).map((o) => o.name),
        fromSite: false,
        state: edit.action === Action.ADD ? "new" : "lost",
      }),
    ),
  ];
}

/** A section that does not exist yet. */
export const newEntry = (
  name: string,
  type: string,
  values: Values = {},
): Entry => ({
  key: "new",
  package: name,
  type,
  name: "",
  values,
  hidden: [],
  fromSite: false,
  state: "new",
});

export const one = (entry: Entry | undefined, option: string) =>
  entry?.values[option]?.join(" ") ?? "";

/** The switches of UCI. `on` is what the router does without the option. */
export function isOn(value: string, on: boolean) {
  if (["1", "on", "true", "yes", "enabled"].includes(value)) return true;
  return value === "" && on;
}

export type Change = { values: string[]; list: boolean };

const without = (settings: DeviceSettings, { edit, section }: Entry) =>
  settings.edits.filter(
    (e) =>
      !(edit && e.package === edit.package && e.name === edit.name) &&
      !(section && e.package === edit?.package && isAbout(e, section)),
  );

/** Forgets the change. The router keeps what it has already. */
export const undo = (
  settings: DeviceSettings,
  entry: Entry,
): DeviceSettings => ({ ...settings, edits: without(settings, entry) });

/** Saves only what differs from the router, so that the rest stays its own. */
export function change(
  settings: DeviceSettings,
  entry: Entry,
  changes: Record<string, Change>,
  label: string,
): DeviceSettings {
  const { section, edit } = entry;
  const adding = !section && edit?.action !== Action.CHANGE;
  const isOurs = !section || edit?.action === Action.ADD;
  const before = read(section?.options ?? []);
  const options = new Map(
    // Asking to keep a section takes back its removal.
    (edit?.action === Action.REMOVE ? [] : (edit?.options ?? [])).map((o) => [
      o.name,
      o,
    ]),
  );
  for (const [name, { values, list }] of Object.entries(changes)) {
    const value: Option["value"] =
      values.length === 0
        ? { case: undefined }
        : list
          ? { case: "list", value: { $typeName: LIST, values } }
          : { case: "scalar", value: values.join(" ") };
    const old = options.get(name);
    const isApplied = old && !old.hidden && same(valuesOf(old), values);
    if (isOurs ? values.length === 0 : !isApplied && same(before[name], values))
      options.delete(name);
    else if (!isApplied)
      options.set(name, create(OptionSchema, { name, value }));
  }
  const rest = without(settings, entry);
  if (!isOurs && options.size === 0) return { ...settings, edits: rest };
  const saved = create(EditSchema, {
    action: adding || isOurs ? Action.ADD : Action.CHANGE,
    package: entry.package,
    type: entry.type,
    name: edit?.name || entry.name,
    origin: edit?.origin ?? (entry.name ? undefined : section?.fingerprint),
    options: [...options.values()],
    label,
  });
  return { ...settings, edits: [...rest, saved] };
}

const LIST = "openwrt_mgmt.agent.v1.StringList";

export function remove(
  settings: DeviceSettings,
  entry: Entry,
  label: string,
): DeviceSettings {
  const { section, edit } = entry;
  const edits = without(settings, entry);
  // What was added here goes away without its edit.
  if (!section || edit?.action === Action.ADD) return { ...settings, edits };
  const removal = create(EditSchema, {
    action: Action.REMOVE,
    package: entry.package,
    type: entry.type,
    name: edit?.name || entry.name,
    origin: edit?.origin ?? (entry.name ? undefined : section.fingerprint),
    label,
  });
  return { ...settings, edits: [...edits, removal] };
}

/** Names that settings refer to, without those that are about to go. */
export const names = (
  detail: DeviceDetail,
  type: "interface" | "zone",
  only: (entry: Entry) => boolean = () => true,
) =>
  entries(detail, type === "zone" ? "firewall" : "network", type)
    .filter((e) => e.state !== "removed" && e.name !== "loopback" && only(e))
    .map((e) => (type === "zone" ? one(e, "name") : e.name))
    .filter((name) => name);

/** What this router calls its LAN. It comes first in the list. */
export const lanOf = ({ networks }: DeviceDetail) =>
  networks[0]?.interface ?? "lan";

/** The device of the LAN, and the one below it if that is a VLAN. */
export function lanDevices(detail: DeviceDetail) {
  const lan = entries(detail, "network", "interface").find(
    (e) => e.name === lanOf(detail),
  );
  const device = one(lan, "device");
  const vlan = entries(detail, "network", "device").find(
    (e) => one(e, "name") === device,
  );
  return [device, one(vlan, "ifname") || device.replace(/\.\d+$/, "")];
}

const isV4 = (address = "") => /^\d+(\.\d+){3}$/.test(address);

/**
 * Where a browser in the same network or tailnet finds LuCI. With HTTPS, unless
 * the router has none or the config it has now does not insist on it.
 */
export function luciLinks(detail: DeviceDetail) {
  const { report } = detail;
  if (!report?.https) return [];
  const servers = report.config.find((p) => p.name === "uhttpd")?.sections;
  const luci = servers?.find((s) => s.name === "main");
  const [only = ""] = read(luci?.options ?? []).redirect_https ?? [];
  const isSecure = report.https === Https.ON && isOn(only, false);
  const lan = report.interfaces.find((i) => i.name === lanOf(detail));
  const { state, addresses } = report.tailscale ?? {};
  const first = (addresses: string[] = []) =>
    addresses.map((a) => a.split("/")[0]).find(isV4);
  return [
    { where: "LAN", ip: first(lan?.addresses) },
    { where: "tailnet", ip: first(state === "Running" ? addresses : []) },
  ].flatMap(({ where, ip }) =>
    ip ? [{ where, ip, url: `http${isSecure ? "s" : ""}://${ip}/` }] : [],
  );
}
