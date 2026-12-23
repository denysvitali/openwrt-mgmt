import { create } from "@bufbuild/protobuf";
import {
  Alert,
  Badge,
  Button,
  Checkbox,
  Group,
  Code as Inline,
  NativeSelect,
  PasswordInput,
  Stack,
  Switch,
  TextInput,
  ThemeIcon,
} from "@mantine/core";
import {
  IconGitCompare,
  IconMapPin2,
  IconPencil,
  IconPlus,
  IconSettings,
  IconSitemap,
  IconWifi,
  IconWifiOff,
  IconWorld,
} from "@tabler/icons-react";
import { type ReactNode, useState } from "react";
import type {
  Device,
  SiteDetail,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import {
  Band,
  type Network,
  NetworkSchema,
  type Reservation,
  ReservationSchema,
  Security,
  type SiteSettings,
  SiteSettingsSchema,
  type Wifi,
  WifiSchema,
} from "../gen/openwrt_mgmt/settings/v1/settings_pb";
import { type Act, Loading } from "./App";
import * as api from "./api";
import { needsReview, Review } from "./Review";
import {
  ErrorNotice,
  FormDialog,
  Header,
  IconButton,
  Row,
  Section,
  useAction,
  useLoad,
} from "./ui";

const BANDS = [
  [Band.BAND_2G, "2.4 GHz"],
  [Band.BAND_5G, "5 GHz"],
  [Band.BAND_6G, "6 GHz"],
] as const;
const SECURITY = [
  [Security.WPA2_WPA3, "WPA2 and WPA3 (recommended)"],
  [Security.WPA3, "WPA3 only"],
  [Security.WPA2, "WPA2 only, for old devices"],
  [Security.OPEN, "Open, without a password"],
] as const;

const settingsOf = (detail: SiteDetail) =>
  detail.settings ?? create(SiteSettingsSchema);

type Item = { id: number };
type Editing =
  | { kind: "site" }
  | { kind: "wifi"; item: Wifi }
  | { kind: "network"; item: Network }
  | { kind: "reservation"; item: Reservation };

export function Site({
  id,
  autoUpdate,
  devices,
  act,
}: {
  id: bigint;
  autoUpdate: boolean;
  devices: Device[];
  act: Act;
}) {
  const { data: detail, error, reload } = useLoad(() => api.site(id), [id]);
  // With what it was opened on, so that saving notices changes by others.
  const [editing, setEditing] = useState<Editing & { detail: SiteDetail }>();
  const [reviewing, setReviewing] = useState(false);
  const updating = useAction();

  if (!detail) return error ? <ErrorNotice>{error}</ErrorNotice> : <Loading />;

  const settings = settingsOf(detail);
  const waiting = devices.filter((d) => d.approved && needsReview(d)).length;
  const edit = (what: Editing) => setEditing({ ...what, detail });
  const networkName = (network: number) =>
    network === 0
      ? "LAN"
      : settings.networks.find((n) => n.id === network)?.name;
  const nextVlan = Math.max(10, ...settings.networks.map((n) => n.vlan)) + 10;

  const dialog = editing && {
    id,
    act,
    detail: editing.detail,
    onClose: () => setEditing(undefined),
    onSaved: () => {
      setEditing(undefined);
      reload();
    },
  };

  return (
    <>
      <Header
        title={detail.name}
        back={{ href: "#sites", label: "Sites" }}
        about="Every router of the site gets these settings"
      >
        {!detail.unavailable && (
          <Button
            variant="default"
            className="edits"
            style={{ flexShrink: 0 }}
            leftSection={<IconSettings size={18} />}
            onClick={() => edit({ kind: "site" })}
          >
            Edit site
          </Button>
        )}
      </Header>

      {detail.unavailable && <ErrorNotice>{detail.unavailable}</ErrorNotice>}
      {waiting > 0 && (
        <Alert
          color="orange"
          icon={<IconGitCompare size={20} />}
          title={
            waiting === 1
              ? "1 router differs from these settings"
              : `${waiting} routers differ from these settings`
          }
        >
          <Stack gap="sm" align="flex-start">
            Nothing changes until you apply them.
            <Button
              className="edits"
              size="xs"
              onClick={() => setReviewing(true)}
            >
              Review changes
            </Button>
          </Stack>
        </Alert>
      )}
      {settings.wifi.length > 0 && !settings.country && (
        <Alert color="blue" icon={<IconWorld size={20} />}>
          Set the country of the site. Many routers keep 5 GHz off without it.
        </Alert>
      )}

      {!detail.unavailable && (
        <>
          <List
            title="Wi-Fi"
            about="On every router of this site"
            icon={(w) =>
              w.disabled ? <IconWifiOff size={18} /> : <IconWifi size={18} />
            }
            empty="Wi-Fi networks you add here go to every router of this site."
            add="Add Wi-Fi"
            onAdd={() =>
              edit({
                kind: "wifi",
                item: create(WifiSchema, {
                  security: Security.WPA2_WPA3,
                  bands: [Band.BAND_2G, Band.BAND_5G],
                }),
              })
            }
            items={settings.wifi}
            onEdit={(item) => edit({ kind: "wifi", item })}
            label={(w) => w.ssid}
          >
            {(w) => (
              <>
                {w.disabled && <Badge color="gray">Off</Badge>}
                {w.security === Security.OPEN && (
                  <Badge color="orange">Open</Badge>
                )}
                {BANDS.filter(([b]) => w.bands.includes(b)).map(([b, name]) => (
                  <span key={b}>{name}</span>
                ))}
                <span>{networkName(w.network)}</span>
              </>
            )}
          </List>
          <List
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
                }),
              })
            }
            items={settings.networks}
            onEdit={(item) => edit({ kind: "network", item })}
            label={(n) => n.name}
          >
            {(n) => (
              <>
                <span>
                  {n.reachesLan ? "Reaches the LAN" : "Internet only"}
                </span>
                <span>VLAN {n.vlan}</span>
                <Inline>{n.address}</Inline>
              </>
            )}
          </List>
          <List
            title="Fixed addresses"
            icon={() => <IconMapPin2 size={18} />}
            empty="Give a device the same IP address every time."
            add="Add address"
            onAdd={() =>
              edit({ kind: "reservation", item: create(ReservationSchema) })
            }
            items={settings.reservations}
            onEdit={(item) => edit({ kind: "reservation", item })}
            label={(r) => r.name}
          >
            {(r) => (
              <>
                <Inline>{r.ip}</Inline>
                <Inline>{r.mac}</Inline>
              </>
            )}
          </List>
        </>
      )}

      <Section title="Agent updates">
        <Switch
          label="Keep the agents on these routers up to date"
          description="One router goes first, and the others follow once it works. A router goes back to its old agent if the new one cannot connect. This does not update OpenWrt itself."
          checked={autoUpdate}
          disabled={updating.busy}
          onChange={(e) => {
            const on = e.target.checked;
            updating.run(() => act(() => api.setAutoUpdate(id, on)));
          }}
        />
        {updating.error && <ErrorNotice>{updating.error}</ErrorNotice>}
      </Section>

      {reviewing && (
        <Review site={id} act={act} onClose={() => setReviewing(false)} />
      )}
      {dialog && editing.kind === "site" && <SiteForm {...dialog} />}
      {dialog && editing.kind === "wifi" && (
        <WifiForm {...dialog} item={editing.item} />
      )}
      {dialog && editing.kind === "network" && (
        <NetworkForm {...dialog} item={editing.item} />
      )}
      {dialog && editing.kind === "reservation" && (
        <ReservationForm {...dialog} item={editing.item} />
      )}
    </>
  );
}

function List<T extends Item>({
  title,
  about,
  icon,
  empty,
  add,
  onAdd,
  items,
  onEdit,
  label,
  children,
}: {
  title: string;
  about?: string;
  icon: (item: T) => ReactNode;
  empty: string;
  add: string;
  onAdd: () => void;
  items: T[];
  onEdit: (item: T) => void;
  label: (item: T) => string;
  children: (item: T) => ReactNode;
}) {
  return (
    <Section
      title={title}
      about={items.length === 0 ? empty : about}
      action={
        <Button
          className="edits"
          variant="light"
          style={{ flexShrink: 0 }}
          leftSection={<IconPlus size={18} />}
          onClick={onAdd}
        >
          {add}
        </Button>
      }
    >
      {items.length > 0 && (
        <ul className="rows">
          {items.map((item) => (
            <Row
              key={item.id}
              icon={
                <ThemeIcon variant="light" size="lg">
                  {icon(item)}
                </ThemeIcon>
              }
              title={label(item)}
              facts={children(item)}
            >
              <IconButton
                label={`Edit ${label(item)}`}
                onClick={() => onEdit(item)}
              >
                <IconPencil size={18} />
              </IconButton>
            </Row>
          ))}
        </ul>
      )}
    </Section>
  );
}

type FormProps = {
  id: bigint;
  detail: SiteDetail;
  act: Act;
  onClose: () => void;
  onSaved: () => void;
};

/** What a dialog needs to save the whole site with one thing changed. */
const saving = (
  { id, detail, act, onClose, onSaved }: FormProps,
  change: () => { name?: string; settings: SiteSettings },
) => ({
  act,
  onClose,
  onSaved,
  action: () => api.saveSite(id, { ...detail, ...change() }),
});

const put = <T extends Item>(items: T[], item: T) =>
  item.id === 0
    ? [...items, item]
    : items.map((i) => (i.id === item.id ? item : i));

/** Removing is saving without the item. It reaches the routers when applied. */
function removal<T extends Item>(
  { id, detail }: FormProps,
  items: T[],
  item: T,
  settings: (items: T[]) => Partial<SiteSettings>,
) {
  if (item.id === 0) return undefined;
  const rest = settings(items.filter((i) => i.id !== item.id));
  return {
    action: () =>
      api.saveSite(id, {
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

function SiteForm(props: FormProps) {
  const settings = settingsOf(props.detail);
  const [name, setName] = useState(props.detail.name);
  const [country, setCountry] = useState(settings.country);
  return (
    <FormDialog
      {...saving(props, () => ({ name, settings: { ...settings, country } }))}
      title="Edit site"
      remove={{
        label: "Remove site",
        action: async () => {
          await api.removeSite(props.id);
          location.hash = "#sites";
        },
      }}
    >
      <TextInput
        label="Name"
        required
        maxLength={64}
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
      <NativeSelect
        label="Country"
        description="Decides which Wi-Fi channels and power are allowed."
        value={country}
        onChange={(e) => setCountry(e.target.value)}
        data={[
          { value: "", label: "Leave what each router has" },
          ...countryList(),
        ]}
      />
    </FormDialog>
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
      <Switch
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
        data={[
          { value: "0", label: "LAN" },
          ...settings.networks.map((n) => ({
            value: String(n.id),
            label: n.name,
          })),
        ]}
      />
      <Switch
        label="Devices cannot reach each other"
        checked={wifi.isolate}
        onChange={(e) => set({ isolate: e.target.checked })}
      />
      <Switch
        label="Hide the name"
        checked={wifi.hidden}
        onChange={(e) => set({ hidden: e.target.checked })}
      />
    </FormDialog>
  );
}

function NetworkForm({ item, ...props }: FormProps & { item: Network }) {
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
        description="With the size of the network, such as 10.0.20.1/24. Devices get addresses from it automatically."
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
        label="Can reach the LAN and the router itself"
        checked={network.reachesLan}
        onChange={(e) => set({ reachesLan: e.target.checked })}
      />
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
