import { create } from "@bufbuild/protobuf";
import {
  Alert,
  Anchor,
  Badge,
  Button,
  Card,
  Checkbox,
  EmptyState,
  Group,
  Input,
  NativeSelect,
  PasswordInput,
  Radio,
  Stack,
  Switch,
  Tabs,
  Text,
  TextInput,
  Title,
} from "@mantine/core";
import { useMediaQuery } from "@mantine/hooks";
import {
  IconBan,
  IconGauge,
  IconMapPin,
  IconMapPin2,
  IconPlayerPause,
  IconPlus,
  IconSettings,
  IconSitemap,
  IconWifi,
  IconWifiOff,
  IconWorld,
} from "@tabler/icons-react";
import { type ReactNode, useContext, useEffect, useRef, useState } from "react";
import type {
  ArchivedDevice,
  Blueprint,
  Device,
  SiteDetail,
  Site as SiteInfo,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import {
  Band,
  type BlockedDevice,
  BlockedDeviceSchema,
  type Hours,
  HoursSchema,
  type Network,
  NetworkSchema,
  type Reservation,
  ReservationSchema,
  Security,
  type SiteSettings,
  SiteSettingsSchema,
  type Wifi,
  type WifiPassword,
  WifiPasswordSchema,
  WifiSchema,
} from "../gen/openwrt_mgmt/settings/v1/settings_pb";
import { type Act, Loading } from "./App";
import { Archive } from "./Archived";
import * as api from "./api";
import { BANDS, Channels } from "./Channels";
import { Months } from "./Daily";
import { RouterList } from "./Devices";
import { Guide, useGuide } from "./Guide";
import { Outages } from "./Outages";
import { isOnlyMonitored, onlyMonitored } from "./Review";
import { Rollout } from "./Rollout";
import { Shared } from "./Shared";
import { Health } from "./Sites";
import { TokenSection } from "./Tokens";
import {
  Access,
  CanEdit,
  type Column,
  ErrorNotice,
  Facts,
  FormDialog,
  List,
  nameOf,
  Section,
  Status,
  useAction,
  useLoad,
} from "./ui";
import { useView } from "./view";
import { Days, hoursOf, Time, WindowSection } from "./Window";
import { Wiring } from "./Wiring";

const SECURITY = [
  [Security.WPA2_WPA3, "WPA2 and WPA3 (recommended)"],
  [Security.WPA3, "WPA3 only"],
  [Security.WPA2, "WPA2 only, for old devices or several passwords"],
  [Security.OPEN, "Open, without a password"],
] as const;

const SECURITY_SHORT: Partial<Record<Security, string>> = {
  [Security.WPA2_WPA3]: "WPA2/WPA3",
  [Security.WPA3]: "WPA3",
  [Security.WPA2]: "WPA2",
};

export const settingsOf = (detail: SiteDetail) =>
  detail.settings ?? create(SiteSettingsSchema);

/** The settings are only there if the server can read them. */
const TABS = [
  { id: "overview", title: "Overview", icon: IconGauge },
  { id: "wifi", title: "Wi-Fi", icon: IconWifi, items: "wifi" },
  { id: "networks", title: "Networks", icon: IconSitemap, items: "networks" },
  {
    id: "addresses",
    title: "Addresses",
    icon: IconMapPin2,
    items: "reservations",
  },
  { id: "settings", title: "Settings", icon: IconSettings },
] as const;

export const partOfSite = (id: string) => TABS.find((t) => t.id === id)?.title;

/** So that 192.168.1.9 comes before 192.168.1.10. */
const ipNumber = (ip: string) =>
  ip.split(".").reduce((n, part) => n * 256 + Number(part), 0);

type Item = { id: number };
/** One of the lists below, or the thing they belong to. */
export type Editing =
  | { kind: "site" }
  | { kind: "wifi"; item: Wifi }
  | { kind: "network"; item: Network }
  | { kind: "reservation"; item: Reservation }
  | { kind: "limited"; item: BlockedDevice };

export function Site({
  site,
  sites,
  blueprints,
  devices,
  archived,
  rollingAgent,
  loadedAt,
  act,
  onAddRouter,
}: {
  site: SiteInfo;
  /** All of the organization, and all routers. */
  sites: SiteInfo[];
  blueprints: Blueprint[];
  devices: Device[];
  archived: ArchivedDevice[];
  /** Empty if the server only offers releases. */
  rollingAgent: string;
  loadedAt?: Date;
  act: Act;
  onAddRouter: () => void;
}) {
  const { id } = site;
  const routers = devices.filter((d) => d.siteId === id);
  const { data: detail, error, reload } = useLoad(() => api.site(id), [id]);
  // With what it was opened on, so that saving notices changes by others.
  const [editing, setEditing] = useState<Editing & { detail: SiteDetail }>();

  const { guided, hide } = useGuide(id, detail);
  const { whole } = useContext(Access);
  const { tab } = useView();
  const wide = useMediaQuery("(min-width: 62em)", undefined, {
    getInitialValueInEffect: false,
  });

  const list = useRef<HTMLDivElement>(null);
  const loaded = !!detail;
  // On small screens, the tab may be out of sight.
  // biome-ignore lint/correctness/useExhaustiveDependencies: when it changes
  useEffect(() => {
    const element = list.current?.querySelector<HTMLElement>("[data-active]");
    list.current?.scrollTo({ left: (element?.offsetLeft ?? 0) - 100 });
  }, [tab, wide, loaded]);

  if (!detail) return error ? <ErrorNotice>{error}</ErrorNotice> : <Loading />;

  const settings = settingsOf(detail);
  const monitored = routers.filter((d) => d.approved && isOnlyMonitored(d));
  const limited = [...settings.paused, ...settings.blocked];
  const edit = (what: Editing) => setEditing({ ...what, detail });

  const dialog = editing && {
    save: (detail: SiteDetail) => api.saveSite(id, detail),
    act,
    detail: editing.detail,
    onClose: () => setEditing(undefined),
    onSaved: () => {
      setEditing(undefined);
      reload();
    },
  };

  const tabs = TABS.filter((t) => !("items" in t) || !detail.unavailable);
  const active = tabs.find((t) => t.id === tab)?.id ?? "overview";

  function part(detail: SiteDetail) {
    switch (active) {
      case "wifi":
        return (
          <>
            <WifiItems detail={detail} edit={edit} />
            {routers.some((d) => d.approved) && (
              <Channels site={id} devices={routers} act={act} />
            )}
            {limited.length > 0 && (
              <Items
                title="Paused and blocked devices"
                about="Paused ones do not reach the internet, blocked ones cannot join the Wi-Fi"
                icon={(d) =>
                  d && settings.paused.includes(d) ? (
                    <IconPlayerPause size={18} />
                  ) : (
                    <IconBan size={18} />
                  )
                }
                add="Pause or block"
                onAdd={() =>
                  edit({ kind: "limited", item: create(BlockedDeviceSchema) })
                }
                items={limited}
                onEdit={(item) => edit({ kind: "limited", item })}
                label={(d) => d.name || d.mac}
                columns={[
                  {
                    title: "Status",
                    cell: (d) =>
                      settings.paused.includes(d)
                        ? ["Paused", d.hours.map(hoursOf).join(", ")]
                            .filter(Boolean)
                            .join(": ")
                        : "Blocked",
                  },
                  { title: "MAC address", plain: true, cell: (d) => d.mac },
                ]}
              />
            )}
          </>
        );
      case "networks":
        return <NetworkItems detail={detail} edit={edit} />;
      case "addresses":
        return (
          <Items
            title="Fixed addresses"
            about="These devices get the same IP address every time"
            order="In the order they were added"
            icon={() => <IconMapPin2 size={18} />}
            empty="Give a device the same IP address every time."
            add="Add address"
            onAdd={() =>
              edit({ kind: "reservation", item: create(ReservationSchema) })
            }
            items={settings.reservations}
            onEdit={(item) => edit({ kind: "reservation", item })}
            label={(r) => r.name}
            columns={[
              {
                title: "IP address",
                plain: true,
                cell: (r) => r.ip,
                by: (r) => ipNumber(r.ip),
              },
              { title: "MAC address", plain: true, cell: (r) => r.mac },
            ]}
          />
        );
      case "settings":
        return (
          <>
            <Section
              title="Site"
              action={
                !detail.unavailable && (
                  <Button
                    variant="default"
                    className="edits"
                    onClick={() => edit({ kind: "site" })}
                  >
                    Edit site
                  </Button>
                )
              }
            >
              <Facts
                facts={[
                  ["Name", detail.name],
                  [
                    "Country",
                    !detail.unavailable &&
                      (countryName(settings.country) || "What each router has"),
                  ],
                  [
                    "LuCI",
                    !detail.unavailable &&
                      (settings.withoutHttps
                        ? "Also opens without encryption"
                        : "Always uses HTTPS"),
                  ],
                ]}
              />
            </Section>
            {whole && !detail.unavailable && (
              <Shared
                site={site}
                sites={sites}
                blueprints={blueprints}
                detail={detail}
                act={act}
                onSaved={reload}
              />
            )}
            <Updates site={site} rollingAgent={rollingAgent} act={act} />
            <WindowSection site={site} act={act} />
            <TokenSection site={site} act={act} />
          </>
        );
      default:
        return (
          <>
            {guided && (
              <Guide
                devices={routers}
                onAddRouter={onAddRouter}
                onAddWifi={() => edit({ kind: "wifi", item: newWifi() })}
                onHide={hide}
              />
            )}
            {(routers.length > 0 || !guided) && (
              <Routers devices={routers} onAdd={onAddRouter} />
            )}
            {routers.some((d) => d.approved && d.online) && (
              <Wiring
                devices={routers.filter((d) => d.approved)}
                loadedAt={loadedAt}
              />
            )}
            {routers.some((d) => d.approved) && (
              <>
                <Outages
                  of={`sites/${id}`}
                  devices={routers}
                  loadedAt={loadedAt}
                />
                <Months of={`sites/${id}`} name={site.name} many />
              </>
            )}
            <Archive
              routers={archived.filter((d) => d.siteId === id)}
              devices={devices}
            />
          </>
        );
    }
  }

  return (
    <>
      <div className="router-id">
        <span className="router-icon">
          <IconMapPin size={26} stroke={1.6} />
        </span>
        <div className="router-name">
          <Text size="xs">
            <Anchor href="#sites" inherit c="dimmed">
              <span aria-hidden>‹</span> Sites
            </Anchor>
          </Text>
          <Title order={1} size="xl" lineClamp={2}>
            {detail.name}
          </Title>
          <Health devices={routers} />
        </div>
      </div>
      <Tabs
        className="router"
        value={active}
        onChange={(to) => {
          location.hash = `#sites/${id}/${to}`;
        }}
        // Each part is a step for the back button.
        activateTabWithKeyboard={false}
        keepMounted={false}
        orientation={wide ? "vertical" : "horizontal"}
      >
        <div className="router-parts">
          <Tabs.List
            ref={list}
            className={wide ? "side-tabs" : "scroll-tabs"}
            aria-label={`Parts of ${detail.name}`}
          >
            {tabs.map(({ id, title, icon: Icon, ...rest }) => (
              <Tabs.Tab
                key={id}
                value={id}
                // All of them fit on a phone without icons.
                leftSection={wide && <Icon size={18} stroke={1.6} />}
                rightSection={
                  "items" in rest && (
                    <Text span size="xs" c="dimmed" className="number">
                      {settings[rest.items].length}
                    </Text>
                  )
                }
              >
                {title}
              </Tabs.Tab>
            ))}
          </Tabs.List>
        </div>
        <Tabs.Panel value={active}>
          <Stack gap="md">
            {detail.unavailable && (
              <ErrorNotice>{detail.unavailable}</ErrorNotice>
            )}
            <Rollout devices={routers.filter((d) => d.approved)} act={act} />
            {!detail.unavailable &&
              settings.wifi.length > 0 &&
              !settings.country && (
                <Country id={id} detail={detail} act={act} onSaved={reload} />
              )}
            {monitored.length > 0 &&
              tabs.some(
                (t) =>
                  t.id === active &&
                  "items" in t &&
                  settings[t.items].length > 0,
              ) && (
                <Text size="sm" c="dimmed">
                  {onlyMonitored(monitored.map(nameOf))}
                </Text>
              )}
            {part(detail)}
          </Stack>
        </Tabs.Panel>
      </Tabs>

      {dialog && editing.kind === "site" && <SiteForm {...dialog} id={id} />}
      {dialog && <SharedForm {...dialog} editing={editing} />}
      {dialog && editing.kind === "reservation" && (
        <ReservationForm {...dialog} item={editing.item} />
      )}
      {dialog && editing.kind === "limited" && (
        <LimitForm {...dialog} item={editing.item} routers={routers} />
      )}
    </>
  );
}

const newWifi = () =>
  create(WifiSchema, {
    security: Security.WPA2_WPA3,
    bands: [Band.BAND_2G, Band.BAND_5G],
  });

type ItemsProps = {
  detail: SiteDetail;
  ofBlueprint?: boolean;
  edit: (what: Editing) => void;
};

/** Marks what a site has from its blueprint. */
const FromAbove = ({ detail, item }: { detail: SiteDetail; item: Item }) =>
  detail.inherited.some((i) => i.id === item.id) && (
    <Badge color="gray">Blueprint</Badge>
  );

export function WifiItems({ detail, ofBlueprint, edit }: ItemsProps) {
  const settings = settingsOf(detail);
  const of = ofBlueprint ? "its sites" : "this site";
  const networkName = (network: number) =>
    network === 0
      ? "LAN"
      : settings.networks.find((n) => n.id === network)?.name;
  return (
    <Items
      title="Wi-Fi"
      about={`On every router of ${of}, unless the router leaves it out`}
      icon={(w) =>
        w?.disabled ? <IconWifiOff size={18} /> : <IconWifi size={18} />
      }
      empty={`Wi-Fi networks you add here go to every router of ${of}.`}
      add="Add Wi-Fi"
      onAdd={() => edit({ kind: "wifi", item: newWifi() })}
      badge={(w) => <FromAbove detail={detail} item={w} />}
      items={settings.wifi}
      onEdit={(item) => edit({ kind: "wifi", item })}
      label={(w) => w.ssid}
      columns={[
        {
          title: "Status",
          cell: (w) => (
            <Status color={w.disabled ? "gray" : "green"}>
              {w.disabled ? "Off" : "On"}
            </Status>
          ),
        },
        {
          title: "Bands",
          plain: true,
          cell: (w) =>
            BANDS.filter(([b]) => w.bands.includes(b))
              .map(([, name]) => name)
              .join(", "),
        },
        { title: "Network", cell: (w) => networkName(w.network) },
        {
          title: "Security",
          plain: true,
          cell: (w) =>
            w.security === Security.OPEN ? (
              <Status color="orange">Open</Status>
            ) : (
              SECURITY_SHORT[w.security]
            ),
        },
        {
          title: "Options",
          cell: (w) =>
            [
              w.hidden && "Hidden",
              w.fastRoaming && "Fast roaming",
              w.isolate && "Devices separated",
              w.passwords.length > 0 && `${w.passwords.length + 1} passwords`,
            ]
              .filter(Boolean)
              .join(", "),
        },
      ]}
    />
  );
}

export function NetworkItems({ detail, ofBlueprint, edit }: ItemsProps) {
  const settings = settingsOf(detail);
  const nextVlan = Math.max(10, ...settings.networks.map((n) => n.vlan)) + 10;
  return (
    <Items
      title="Networks"
      about="Next to the LAN, each on its own VLAN"
      icon={() => <IconSitemap size={18} />}
      empty="Add a network to keep guests or smart devices away from your LAN. The LAN itself is set up on each router."
      add="Add network"
      onAdd={() =>
        edit({
          kind: "network",
          item: create(NetworkSchema, {
            vlan: nextVlan,
            address: `10.0.${nextVlan % 256}.1/24`,
            ipv6: true,
          }),
        })
      }
      badge={(n) => <FromAbove detail={detail} item={n} />}
      items={settings.networks}
      onEdit={(item) => edit({ kind: "network", item })}
      label={(n) => n.name}
      columns={[
        { title: "VLAN", cell: (n) => n.vlan },
        {
          title: ofBlueprint ? "Gateway, or the next free" : "Gateway",
          cell: (n) => n.address,
        },
        { title: "IPv6", cell: (n) => (n.ipv6 ? "On" : "Off") },
        {
          title: "Wi-Fi",
          cell: (n) =>
            settings.wifi
              .filter(
                (w) =>
                  w.network === n.id ||
                  w.passwords.some((p) => p.network === n.id),
              )
              .map((w) => w.ssid)
              .join(", "),
        },
        {
          title: "Reaches",
          cell: (n) =>
            [!n.withoutInternet && "Internet", n.reachesLan && "LAN"]
              .filter(Boolean)
              .join(" and ") || "Nothing",
        },
        {
          title: "Reached from",
          cell: (n) => (n.reachedFromLan ? "LAN" : "Nowhere"),
        },
        {
          title: "Filter",
          cell: (n) => serviceOf(n.dns)?.label ?? (n.dns.join(", ") || "None"),
        },
      ]}
    />
  );
}

function Routers({ devices, onAdd }: { devices: Device[]; onAdd: () => void }) {
  const approved = devices.filter((d) => d.approved);
  const pending = devices.length - approved.length;
  return (
    <Section
      title="Routers"
      about={
        devices.length === 0 &&
        "Routers you add here get the Wi-Fi, networks and addresses of this site."
      }
      action={
        <Button
          className="edits"
          variant="light"
          style={{ flexShrink: 0 }}
          leftSection={<IconPlus size={18} />}
          onClick={onAdd}
        >
          Add router
        </Button>
      }
    >
      {pending > 0 && (
        <Status color="orange">
          <Anchor href="#routers">
            {pending} {pending === 1 ? "router waits" : "routers wait"} for
            approval
          </Anchor>
        </Status>
      )}
      <RouterList devices={approved} />
    </Section>
  );
}

/** Without one, a router may only use the few channels every country allows. */
function Country({
  id,
  detail,
  act,
  onSaved,
}: {
  id: bigint;
  detail: SiteDetail;
  act: Act;
  onSaved: () => void;
}) {
  const { busy, error, run } = useAction();
  const country = detail.suggestedCountry;
  const settings = { ...settingsOf(detail), country };
  return (
    <Alert color="blue" icon={<IconWorld size={20} />}>
      <Group justify="space-between" gap="sm">
        <Text size="sm" flex="1 1 240px">
          Set the country of the site. Many routers keep 5 GHz off without it.
        </Text>
        {country && (
          <Button
            className="edits"
            size="xs"
            loading={busy}
            onClick={async () => {
              const save = () => api.saveSite(id, { ...detail, settings });
              if (await run(() => act(save))) onSaved();
            }}
          >
            Use {countryName(country)}, like the routers
          </Button>
        )}
      </Group>
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </Alert>
  );
}

function Updates({
  site: { id, autoUpdate, rollingUpdates },
  rollingAgent,
  act,
}: {
  site: SiteInfo;
  rollingAgent: string;
  act: Act;
}) {
  const { busy, error, run } = useAction();
  const canEdit = useContext(CanEdit);
  return (
    <Section
      title="Agent updates"
      about="The agent connects a router to this server. OpenWrt itself is not updated."
    >
      <Switch
        label="Keep the agents of these routers up to date"
        description="One router goes first, and the others follow once it works. A router goes back to its old agent if the new one does not."
        checked={autoUpdate}
        disabled={busy || !canEdit}
        onChange={(e) => {
          const on = e.target.checked;
          run(() => act(() => api.setAutoUpdate(id, on)));
        }}
      />
      <Switch
        label="Rolling: do not wait for releases"
        description={
          rollingAgent
            ? `These routers get every new version as soon as its tests pass, now ${rollingAgent}. Good for trying things out, but expect a few seconds offline more often.`
            : "This server only offers releases. Its rolling version offers more."
        }
        checked={rollingUpdates}
        disabled={busy || !canEdit || (!rollingAgent && !rollingUpdates)}
        onChange={(e) => {
          const on = e.target.checked;
          run(() => act(() => api.setRollingUpdates(id, on)));
        }}
      />
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </Section>
  );
}

function Items<T extends Item>({
  title,
  about,
  icon,
  empty,
  add,
  onAdd,
  items,
  badge,
  onEdit,
  label,
  columns,
  order,
}: {
  title: string;
  about?: string;
  /** Without an item if there is none. */
  icon: (item?: T) => ReactNode;
  empty?: string;
  add: string;
  onAdd: () => void;
  items: T[];
  badge?: (item: T) => ReactNode;
  onEdit: (item: T) => void;
  label: (item: T) => string;
  columns: Column<T>[];
  order?: string;
}) {
  const button = (
    <Button
      className="edits"
      variant="light"
      style={{ flexShrink: 0 }}
      leftSection={<IconPlus size={18} />}
      onClick={onAdd}
    >
      {add}
    </Button>
  );
  if (items.length === 0)
    return (
      <Card>
        <EmptyState
          icon={icon()}
          title={`No ${title === "Wi-Fi" ? title : title.toLowerCase()} yet`}
          description={empty}
        >
          <EmptyState.Actions>{button}</EmptyState.Actions>
        </EmptyState>
      </Card>
    );
  return (
    <Section title={title} about={about} action={button}>
      <List
        items={items}
        id={(item) => item.id}
        title="Name"
        name={label}
        icon={icon}
        badge={badge}
        columns={columns}
        order={order}
        onOpen={(item) => () => onEdit(item)}
      />
    </Section>
  );
}

type FormProps = {
  save: (detail: SiteDetail) => Promise<unknown>;
  detail: SiteDetail;
  act: Act;
  onClose: () => void;
  onSaved: () => void;
};

/** The dialog for an item of `WifiItems` or `NetworkItems`. */
export function SharedForm({
  editing,
  ...props
}: FormProps & { editing: Editing; ofBlueprint?: boolean }) {
  if (editing.kind === "wifi")
    return <WifiForm {...props} item={editing.item} />;
  if (editing.kind === "network")
    return <NetworkForm {...props} item={editing.item} />;
}

/** What a dialog needs to save the whole site with one thing changed. */
export const saving = (
  { save, detail, act, onClose, onSaved }: FormProps,
  change: () => { name?: string; settings: SiteSettings },
) => ({
  act,
  onClose,
  onSaved,
  action: () => save({ ...detail, ...change() }),
});

const put = <T extends Item>(items: T[], item: T) =>
  item.id === 0
    ? [...items, item]
    : items.map((i) => (i.id === item.id ? item : i));

/** Removing is saving without the item. It reaches the routers when applied. */
function removal<T extends Item>(
  { save, detail }: FormProps,
  items: T[],
  item: T,
  settings: (items: T[]) => Partial<SiteSettings>,
) {
  if (item.id === 0) return undefined;
  const rest = settings(items.filter((i) => i.id !== item.id));
  return {
    action: () =>
      save({
        ...detail,
        settings: { ...settingsOf(detail), ...rest },
      }),
  };
}

let countries: { value: string; label: string }[] | undefined;
/** Everything the browser has a name for. */
function countryList() {
  if (countries) return countries;
  const letters = [..."ABCDEFGHIJKLMNOPQRSTUVWXYZ"];
  const names = new Intl.DisplayNames([], { type: "region", fallback: "none" });
  countries = letters
    .flatMap((a) => letters.map((b) => a + b))
    .map((value) => ({ value, label: names.of(value) ?? "" }))
    // Not countries: the EU, the UN and codes for tests.
    .filter(
      ({ value, label }) => label && !/^(EU|EZ|UN|X[A-J]|ZZ|Q.)$/.test(value),
    )
    .sort((a, b) => a.label.localeCompare(b.label));
  return countries;
}

const countryName = (code: string) =>
  countryList().find((c) => c.value === code)?.label;

/** `none` is what it means to choose nothing. */
export const CountryField = ({
  value,
  none,
  onChange,
}: {
  value: string;
  none: string;
  onChange: (country: string) => void;
}) => (
  <NativeSelect
    label="Country"
    description="Decides which Wi-Fi channels and power are allowed."
    value={value}
    onChange={(e) => onChange(e.target.value)}
    data={[{ value: "", label: none }, ...countryList()]}
  />
);

/** Says in a dialog that the item is not only from here. */
function FromBlueprint({ detail, item }: { detail: SiteDetail; item: Item }) {
  const inherited = detail.inherited.some((i) => i.id === item.id);
  if (!item.id || !inherited) return null;
  return (
    <Text size="sm" c="dimmed">
      This comes from the blueprint of the site. What you change here stays
      different when the blueprint changes.
    </Text>
  );
}

function SiteForm({ id, ...props }: FormProps & { id: bigint }) {
  const settings = settingsOf(props.detail);
  // The others have no way to know which names are taken.
  const { whole } = useContext(Access);
  const [name, setName] = useState(props.detail.name);
  const [country, setCountry] = useState(settings.country);
  const [withoutHttps, setWithoutHttps] = useState(settings.withoutHttps);
  return (
    <FormDialog
      {...saving(props, () => ({
        name,
        settings: { ...settings, country, withoutHttps },
      }))}
      title="Edit site"
      remove={
        whole
          ? {
              label: "Remove site",
              action: async () => {
                await api.removeSite(id);
                location.hash = "#sites";
              },
            }
          : undefined
      }
    >
      {whole && (
        <TextInput
          label="Name"
          required
          maxLength={64}
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
      )}
      <CountryField
        value={country}
        none="Leave what each router has"
        onChange={setCountry}
      />
      <Switch
        labelPosition="left"
        label="Always use HTTPS for LuCI"
        description="The web interface of the routers then opens with https:// only. Browsers may warn about it, because each router makes its own certificate."
        checked={!withoutHttps}
        onChange={(e) => setWithoutHttps(!e.target.checked)}
      />
    </FormDialog>
  );
}

/** As many as the server takes. */
const MAX_PASSWORDS = 32;

const networkOptions = (networks: Network[]) => [
  { value: "0", label: "LAN" },
  ...networks.map((n) => ({ value: String(n.id), label: n.name })),
];

/** So that one can be taken away without a new one for everyone else. */
function OtherPasswords({
  wifi,
  networks,
  onChange,
}: {
  wifi: Wifi;
  networks: Network[];
  onChange: (passwords: WifiPassword[]) => void;
}) {
  const { passwords } = wifi;
  const options = networkOptions(networks);
  const own = options.find((o) => o.value === String(wifi.network))?.label;
  const cannot = wifi.fastRoaming || wifi.isolate;
  const isElsewhere = (p: WifiPassword) =>
    p.network !== undefined && p.network !== wifi.network;
  const set = (index: number, change: Partial<WifiPassword>) =>
    onChange(passwords.map((p, i) => (i === index ? { ...p, ...change } : p)));
  return (
    <Input.Wrapper
      labelElement="div"
      label="Other passwords"
      description="One for each person, for example. Taking it away only locks out those who use it. They need WPA2."
    >
      <Stack gap="lg" mt="xs">
        {passwords.map((p, i) => (
          <Stack
            // biome-ignore lint/suspicious/noArrayIndexKey: new ones have nothing else
            key={i}
            gap="xs"
            role="group"
            aria-label={p.name || "New password"}
          >
            <TextInput
              label="For"
              required
              maxLength={64}
              autoComplete="off"
              placeholder="Anna"
              value={p.name}
              onChange={(e) => set(i, { name: e.target.value })}
            />
            <PasswordInput
              label={`Password of ${p.name || "this person"}`}
              autoComplete="new-password"
              required={p.id === 0}
              minLength={8}
              maxLength={63}
              placeholder={p.id === 0 ? "" : "Unchanged"}
              value={p.password}
              onChange={(e) => set(i, { password: e.target.value })}
            />
            <TextInput
              label="Only for this MAC address"
              autoComplete="off"
              placeholder="Any device"
              value={p.mac}
              onChange={(e) => set(i, { mac: e.target.value })}
            />
            {(networks.length > 0 || p.network !== undefined) && (
              <NativeSelect
                label={`Network for ${p.name || "this person"}`}
                description={
                  cannot
                    ? "Another one does not work with fast roaming or separated devices."
                    : isElsewhere(p) &&
                      "So far only tested with simulated radios. Join with this password once and see under Clients where the device ends up."
                }
                disabled={cannot && !isElsewhere(p)}
                value={p.network ?? ""}
                onChange={(e) =>
                  set(i, {
                    network:
                      e.target.value === ""
                        ? undefined
                        : Number(e.target.value),
                  })
                }
                data={[
                  { value: "", label: `That of the Wi-Fi (${own ?? "none"})` },
                  ...options,
                ]}
              />
            )}
            <Button
              variant="default"
              onClick={() => onChange(passwords.filter((o) => o !== p))}
            >
              Take it away
            </Button>
          </Stack>
        ))}
        {passwords.length < MAX_PASSWORDS && (
          <Button
            variant="default"
            onClick={() => onChange([...passwords, create(WifiPasswordSchema)])}
          >
            Add a password
          </Button>
        )}
      </Stack>
    </Input.Wrapper>
  );
}

function WifiForm({ item, ...props }: FormProps & { item: Wifi }) {
  const settings = settingsOf(props.detail);
  const [wifi, setWifi] = useState(item);
  const set = (change: Partial<Wifi>) => setWifi({ ...wifi, ...change });
  const hadPassword = item.id !== 0 && item.security !== Security.OPEN;
  return (
    <FormDialog
      {...saving(props, () => ({
        settings: { ...settings, wifi: put(settings.wifi, wifi) },
      }))}
      title={item.id ? `Wi-Fi ${item.ssid}` : "Add Wi-Fi"}
      remove={removal(props, settings.wifi, item, (wifi) => ({ wifi }))}
    >
      <FromBlueprint detail={props.detail} item={item} />
      <Switch
        labelPosition="left"
        label="Turned on"
        checked={!wifi.disabled}
        onChange={(e) => set({ disabled: !e.target.checked })}
      />
      <TextInput
        label="Name (SSID)"
        required
        maxLength={32}
        autoComplete="off"
        value={wifi.ssid}
        onChange={(e) => set({ ssid: e.target.value })}
      />
      <NativeSelect
        label="Security"
        value={wifi.security}
        onChange={(e) => set({ security: Number(e.target.value) })}
        data={SECURITY.map(([value, label]) => ({
          value: String(value),
          label,
        }))}
      />
      {wifi.security !== Security.OPEN && (
        <PasswordInput
          label="Password"
          autoComplete="new-password"
          required={!hadPassword}
          minLength={8}
          maxLength={63}
          placeholder={hadPassword ? "Unchanged" : ""}
          value={wifi.password}
          onChange={(e) => set({ password: e.target.value })}
        />
      )}
      {(wifi.security === Security.WPA2 || wifi.passwords.length > 0) && (
        <OtherPasswords
          wifi={wifi}
          networks={settings.networks}
          onChange={(passwords) => set({ passwords })}
        />
      )}
      <Checkbox.Group
        label="Bands"
        value={wifi.bands.map(String)}
        onChange={(bands) => set({ bands: bands.map(Number) })}
      >
        <Group mt="xs">
          {BANDS.map(([band, label]) => (
            <Checkbox key={band} value={String(band)} label={label} />
          ))}
        </Group>
      </Checkbox.Group>
      <NativeSelect
        label="Network"
        value={wifi.network}
        onChange={(e) => set({ network: Number(e.target.value) })}
        data={networkOptions(settings.networks)}
      />
      {wifi.security !== Security.OPEN && (
        <Switch
          labelPosition="left"
          label="Fast roaming"
          description="Devices that move from one router to another reconnect faster, which helps calls. Some older devices cannot join such a Wi-Fi."
          checked={wifi.fastRoaming}
          onChange={(e) => set({ fastRoaming: e.target.checked })}
        />
      )}
      <Switch
        labelPosition="left"
        label="Separate the devices"
        description="They cannot reach each other on the Wi-Fi of the same router. On another router or a cable, they still can."
        checked={wifi.isolate}
        onChange={(e) => set({ isolate: e.target.checked })}
      />
      <Switch
        labelPosition="left"
        label="Hide the name"
        checked={wifi.hidden}
        onChange={(e) => set({ hidden: e.target.checked })}
      />
    </FormDialog>
  );
}

/** They filter for everyone who asks them, without an account. */
const DNS_SERVICES = [
  {
    label: "Block malware (Quad9)",
    dns: ["9.9.9.9", "149.112.112.112", "2620:fe::fe", "2620:fe::9"],
  },
  {
    label: "Block ads and malware (AdGuard)",
    dns: [
      "94.140.14.14",
      "94.140.15.15",
      "2a10:50c0::ad1:ff",
      "2a10:50c0::ad2:ff",
    ],
  },
  {
    label: "Block malware and adult content (Cloudflare)",
    dns: ["1.1.1.3", "1.0.0.3", "2606:4700:4700::1113", "2606:4700:4700::1003"],
  },
];
const serviceOf = (dns: string[]) =>
  DNS_SERVICES.find((s) => s.dns.join() === dns.join());

function DnsFields({
  network,
  set,
}: {
  network: Network;
  set: (change: Partial<Network>) => void;
}) {
  const [own, setOwn] = useState(
    network.dns.length > 0 && !serviceOf(network.dns),
  );
  const [text, setText] = useState(own ? network.dns.join(" ") : "");
  const chosen = own ? "own" : (serviceOf(network.dns)?.label ?? "");
  const split = (text: string) => text.split(/[\s,]+/).filter(Boolean);
  return (
    <>
      <NativeSelect
        label="Filter"
        description="The DNS service that devices are told to use. It learns which sites they look up, and answers nothing for those it blocks."
        value={chosen}
        onChange={(e) => {
          const { value } = e.target;
          setOwn(value === "own");
          const service = DNS_SERVICES.find((s) => s.label === value);
          const dns = value === "own" ? split(text) : (service?.dns ?? []);
          set({ dns, dnsForAll: network.dnsForAll && value !== "" });
        }}
        data={[
          { value: "", label: "None, devices ask the router" },
          ...DNS_SERVICES.map((s) => s.label),
          { value: "own", label: "Another DNS service, such as a Pi-hole" },
        ]}
      />
      {own && (
        <TextInput
          label="Addresses of the DNS service"
          description={
            network.ipv6
              ? "One for IPv4 and one for IPv6, which should never change."
              : "It should never change."
          }
          placeholder="192.168.1.5"
          required
          value={text}
          onChange={(e) => {
            setText(e.target.value);
            set({ dns: split(e.target.value) });
          }}
        />
      )}
      {chosen && (
        <Switch
          labelPosition="left"
          label="Also for devices that bring their own"
          description="Whatever DNS service they ask, this one answers. Encrypted DNS is blocked, but programs that hide it in HTTPS, such as browsers, still get around it."
          checked={network.dnsForAll}
          onChange={(e) => set({ dnsForAll: e.target.checked })}
        />
      )}
    </>
  );
}

function NetworkForm({
  item,
  ofBlueprint,
  ...props
}: FormProps & { item: Network; ofBlueprint?: boolean }) {
  const settings = settingsOf(props.detail);
  const [network, setNetwork] = useState(item);
  const set = (change: Partial<Network>) =>
    setNetwork({ ...network, ...change });
  return (
    <FormDialog
      {...saving(props, () => ({
        settings: { ...settings, networks: put(settings.networks, network) },
      }))}
      title={item.id ? `Network ${item.name}` : "Add network"}
      remove={removal(props, settings.networks, item, (networks) => ({
        networks,
      }))}
    >
      <FromBlueprint detail={props.detail} item={item} />
      <TextInput
        label="Name"
        required
        maxLength={32}
        placeholder="Guests"
        value={network.name}
        onChange={(e) => set({ name: e.target.value })}
      />
      <TextInput
        label="Address of the gateway"
        description={
          ofBlueprint
            ? "With the size of the network, such as 10.0.20.1/24. Each site gets the first one from there that no other has, and keeps it."
            : "With the size of the network, such as 10.0.20.1/24. Devices get addresses from it automatically."
        }
        required
        value={network.address}
        onChange={(e) => set({ address: e.target.value })}
      />
      <TextInput
        label="VLAN"
        description="Routers and access points carry this network to each other on the LAN cable with this number. Switches in between have to let it through."
        type="number"
        required
        min={2}
        max={4094}
        value={network.vlan || ""}
        onChange={(e) => set({ vlan: Number(e.target.value) })}
      />
      <Switch
        labelPosition="left"
        label="IPv6"
        description="Next to IPv4. It only reaches the internet if the provider gives the router more than one IPv6 network, as the LAN comes first."
        checked={network.ipv6}
        onChange={(e) => set({ ipv6: e.target.checked })}
      />
      <Switch
        labelPosition="left"
        label="Can reach the internet"
        checked={!network.withoutInternet}
        onChange={(e) => set({ withoutInternet: !e.target.checked })}
      />
      <Switch
        labelPosition="left"
        label="Can reach the LAN and the router itself"
        checked={network.reachesLan}
        onChange={(e) => set({ reachesLan: e.target.checked })}
      />
      <Switch
        labelPosition="left"
        label="Can be reached from the LAN"
        checked={network.reachedFromLan}
        onChange={(e) => set({ reachedFromLan: e.target.checked })}
      />
      <DnsFields network={network} set={set} />
      <Text size="xs" c="dimmed">
        A router that already has this network of its own keeps the firewall and
        DNS service it has for it.
      </Text>
    </FormDialog>
  );
}

export function ReservationForm({
  item,
  ...props
}: FormProps & { item: Reservation }) {
  const settings = settingsOf(props.detail);
  const [entry, setEntry] = useState(item);
  const set = (change: Partial<Reservation>) =>
    setEntry({ ...entry, ...change });
  return (
    <FormDialog
      {...saving(props, () => ({
        settings: {
          ...settings,
          reservations: put(settings.reservations, entry),
        },
      }))}
      title={item.id ? `Address of ${item.name}` : "Add fixed address"}
      remove={removal(props, settings.reservations, item, (reservations) => ({
        reservations,
      }))}
    >
      <TextInput
        label="Name"
        required
        maxLength={63}
        placeholder="printer"
        value={entry.name}
        onChange={(e) => set({ name: e.target.value })}
      />
      <TextInput
        label="MAC address"
        required
        placeholder="02:00:00:aa:bb:cc"
        value={entry.mac}
        onChange={(e) => set({ mac: e.target.value })}
      />
      <TextInput
        label="IP address"
        required
        placeholder="192.168.1.20"
        value={entry.ip}
        onChange={(e) => set({ ip: e.target.value })}
      />
    </FormDialog>
  );
}

/** As many as the server takes. */
const MAX_HOURS = 4;
/** The nights before a school day. */
const newHours = () =>
  create(HoursSchema, { days: [1, 2, 3, 4, 7], start: 21 * 60, end: 6 * 60 });

/** Keeps a device from the internet or the Wi-Fi. It is on one list at most. */
export function LimitForm({
  item,
  routers,
  ...props
}: FormProps & {
  item: BlockedDevice;
  /** Of the site. */
  routers: Device[];
}) {
  const { detail, save } = props;
  const settings = settingsOf(detail);
  const isBlocked = settings.blocked.some((b) => b.id === item.id);
  const [block, setBlock] = useState(isBlocked);
  const [entry, setEntry] = useState(item);
  const set = (change: Partial<BlockedDevice>) =>
    setEntry({ ...entry, ...change });
  const { hours } = entry;
  const setHours = (index: number, change: Partial<Hours>) =>
    set({
      hours: hours.map((h, i) => (i === index ? { ...h, ...change } : h)),
    });
  const others = (items: BlockedDevice[]) =>
    items.filter((i) => i.id !== item.id);
  const lists = {
    paused: others(settings.paused),
    blocked: others(settings.blocked),
  };
  const isGateway = (d: Device) => d.approved && !d.accessPoint;
  return (
    <FormDialog
      {...saving(props, () => {
        const list = block ? "blocked" : "paused";
        // On the other list, it is a new one.
        const stays = item.id !== 0 && block === isBlocked;
        const items = stays
          ? put(settings[list], entry)
          : [...lists[list], { ...entry, id: 0 }];
        return { settings: { ...settings, ...lists, [list]: items } };
      })}
      title={
        item.id
          ? `${isBlocked ? "Blocked" : "Paused"}: ${item.name || item.mac}`
          : "Pause or block a device"
      }
      remove={
        item.id
          ? {
              label: isBlocked ? "Stop blocking it" : "End the pause",
              action: () =>
                save({ ...detail, settings: { ...settings, ...lists } }),
            }
          : undefined
      }
    >
      <Radio.Group
        label="Once you apply this"
        value={block ? "block" : "pause"}
        onChange={(value) => setBlock(value === "block")}
      >
        <Stack gap="sm" mt="xs">
          <Radio
            value="pause"
            label="Pause: no internet"
            description="It stays connected, by Wi-Fi or cable, and still reaches the devices around it. What it is doing already, such as playing a video, can go on for a while."
          />
          <Radio
            value="block"
            label="Block: not on the Wi-Fi"
            description="It cannot join any Wi-Fi of this site. Wi-Fi that belongs to a router itself still lets it in, and so does a cable."
          />
        </Stack>
      </Radio.Group>
      {!block && (
        <Switch
          labelPosition="left"
          label="Only at certain times"
          checked={hours.length > 0}
          onChange={(e) => set({ hours: e.target.checked ? [newHours()] : [] })}
        />
      )}
      {!block &&
        hours.map((h, i) => (
          // biome-ignore lint/suspicious/noArrayIndexKey: they have nothing else
          <Stack key={i} gap="sm">
            <Days
              label="Starts on"
              days={h.days}
              onChange={(days) => setHours(i, { days })}
            />
            <Group gap="sm" grow>
              <Time
                label="From"
                value={h.start}
                onChange={(start) => setHours(i, { start })}
              />
              <Time
                label={h.end > h.start ? "To" : "To, the next day"}
                value={h.end}
                onChange={(end) => setHours(i, { end })}
              />
            </Group>
            {hours.length > 1 && (
              <Button
                variant="default"
                onClick={() => set({ hours: hours.filter((o) => o !== h) })}
              >
                Remove these times
              </Button>
            )}
          </Stack>
        ))}
      {!block && hours.length > 0 && (
        <>
          {hours.length < MAX_HOURS && (
            <Button
              variant="default"
              onClick={() => set({ hours: [...hours, newHours()] })}
            >
              Add other times
            </Button>
          )}
          <Text size="sm" c="dimmed">
            By the clock of the router, so it needs the right time zone, under
            System.
          </Text>
        </>
      )}
      {!block && !routers.some(isGateway) && (
        <Status color="orange">
          A pause does nothing here, because no router of this site is its
          gateway.
        </Status>
      )}
      <Text size="sm" c="dimmed">
        Neither is a protection: phones can change their address, and are a new
        device then. To keep someone out, change the password.
      </Text>
      <TextInput
        label="Name"
        maxLength={64}
        value={entry.name}
        onChange={(e) => set({ name: e.target.value })}
      />
      <TextInput
        label="MAC address"
        required
        placeholder="02:00:00:aa:bb:cc"
        value={entry.mac}
        onChange={(e) => set({ mac: e.target.value })}
      />
    </FormDialog>
  );
}
