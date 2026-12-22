import { create } from "@bufbuild/protobuf";
import { type ReactNode, type SubmitEvent, useState } from "react";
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
import type { Act } from "./App";
import * as api from "./api";
import "./Site.css";
import { needsReview, Review } from "./Review";
import { Dialog, ErrorNotice, Icon, useAction, useLoad } from "./ui";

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

  if (!detail)
    return error ? (
      <ErrorNotice>{error}</ErrorNotice>
    ) : (
      <p className="muted">Loading…</p>
    );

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
    <div className="detail">
      <header className="detail-header">
        <div>
          <a href="#sites">Sites</a>
          <h1>{detail.name}</h1>
        </div>
        {!detail.unavailable && (
          <button
            type="button"
            className="button edits"
            onClick={() => edit({ kind: "site" })}
          >
            Site settings
          </button>
        )}
      </header>

      {detail.unavailable && <ErrorNotice>{detail.unavailable}</ErrorNotice>}
      {waiting > 0 && (
        <div className="card detail-banner">
          <p>
            <strong>
              {waiting === 1 ? "1 router differs" : `${waiting} routers differ`}{" "}
              from these settings.
            </strong>{" "}
            Nothing changes until you apply them.
          </p>
          <button
            type="button"
            className="button primary edits"
            onClick={() => setReviewing(true)}
          >
            Review changes
          </button>
        </div>
      )}
      {settings.wifi.length > 0 && !settings.country && (
        <p className="muted">
          Set the country in the site settings. Many routers keep 5 GHz off
          without it.
        </p>
      )}

      {!detail.unavailable && (
        <>
          <List
            title="Wi-Fi"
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
                {w.disabled && <span className="badge">Off</span>}
                {w.security === Security.OPEN && (
                  <span className="badge warn">Open</span>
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
            empty="Add a network to keep guests or smart devices away from your LAN. The routers' own LAN is not managed here."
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
                <code>{n.address}</code>
              </>
            )}
          </List>
          <List
            title="Fixed addresses"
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
                <code>{r.ip}</code>
                <code>{r.mac}</code>
              </>
            )}
          </List>
        </>
      )}

      <section className="card detail-section">
        <header>
          <h2>Agent updates</h2>
        </header>
        <div className="site-updates">
          <Check
            label="Keep the agents on these routers up to date"
            checked={autoUpdate}
            onChange={(on) =>
              updating.run(() => act(() => api.setAutoUpdate(id, on)))
            }
          />
          <p className="muted">
            One router goes first, and the others follow once it works. A router
            goes back to its old agent if the new one cannot connect. This does
            not update OpenWrt itself.
          </p>
          {updating.error && <ErrorNotice>{updating.error}</ErrorNotice>}
        </div>
      </section>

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
    </div>
  );
}

function List<T extends Item>({
  title,
  empty,
  add,
  onAdd,
  items,
  onEdit,
  label,
  children,
}: {
  title: string;
  empty: string;
  add: string;
  onAdd: () => void;
  items: T[];
  onEdit: (item: T) => void;
  label: (item: T) => string;
  children: (item: T) => ReactNode;
}) {
  return (
    <section className="card detail-section">
      <header>
        <h2>{title}</h2>
        <button type="button" className="button edits" onClick={onAdd}>
          <Icon name="plus" />
          {add}
        </button>
      </header>
      {items.length === 0 && <p className="muted">{empty}</p>}
      <ul>
        {items.map((item) => (
          <li key={item.id}>
            <strong>{label(item)}</strong>
            <div className="site-facts">{children(item)}</div>
            <button
              type="button"
              className="button edits"
              aria-label={`Edit ${label(item)}`}
              onClick={() => onEdit(item)}
            >
              Edit
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}

type FormProps = {
  id: bigint;
  detail: SiteDetail;
  act: Act;
  onClose: () => void;
  onSaved: () => void;
};

/** A dialog that saves the whole site with one thing changed. */
function Form({
  title,
  id,
  detail,
  act,
  onClose,
  onSaved,
  change,
  remove,
  children,
}: FormProps & {
  title: string;
  change: () => { name?: string; settings: SiteSettings };
  remove?: { label: string; action: () => Promise<unknown> };
  children: ReactNode;
}) {
  const { busy, error, run } = useAction();
  const close = () => busy || onClose();
  async function submit(event: SubmitEvent) {
    event.preventDefault();
    const save = () => api.saveSite(id, { ...detail, ...change() });
    if (await run(() => act(save))) onSaved();
  }
  return (
    <Dialog title={title} onClose={close}>
      <form className="form" onSubmit={submit}>
        {children}
        {error && <ErrorNotice>{error}</ErrorNotice>}
        <div className="dialog-actions">
          {remove && (
            <button
              type="button"
              className="button ghost form-remove"
              aria-disabled={busy}
              onClick={async () => {
                if (await run(() => act(remove.action))) onSaved();
              }}
            >
              <Icon name="trash" />
              {remove.label}
            </button>
          )}
          <button
            type="button"
            className="button"
            aria-disabled={busy}
            onClick={close}
          >
            Cancel
          </button>
          <button type="submit" className="button primary" aria-disabled={busy}>
            {busy ? "Saving…" : "Save"}
          </button>
        </div>
      </form>
    </Dialog>
  );
}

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
    label: "Remove",
    action: () =>
      api.saveSite(id, {
        ...detail,
        settings: { ...settingsOf(detail), ...rest },
      }),
  };
}

let countries: [string, string][] | undefined;
/** Everything the browser has a name for. */
function countryList() {
  if (countries) return countries;
  const letters = [..."ABCDEFGHIJKLMNOPQRSTUVWXYZ"];
  const names = new Intl.DisplayNames([], { type: "region", fallback: "none" });
  countries = letters
    .flatMap((a) => letters.map((b) => a + b))
    .map((code): [string, string] => [code, names.of(code) ?? ""])
    // Not countries: the EU, the UN and codes for tests.
    .filter(([code, name]) => name && !/^(EU|EZ|UN|X[A-J]|ZZ|Q.)$/.test(code))
    .sort((a, b) => a[1].localeCompare(b[1]));
  return countries;
}

function SiteForm(props: FormProps) {
  const settings = settingsOf(props.detail);
  const [name, setName] = useState(props.detail.name);
  const [country, setCountry] = useState(settings.country);
  return (
    <Form
      {...props}
      title="Site settings"
      change={() => ({ name, settings: { ...settings, country } })}
      remove={{
        label: "Remove site",
        action: async () => {
          await api.removeSite(props.id);
          location.hash = "#sites";
        },
      }}
    >
      <label className="field">
        Name
        <input
          className="input"
          required
          maxLength={64}
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
      </label>
      <label className="field">
        Country
        <select
          className="input"
          value={country}
          onChange={(e) => setCountry(e.target.value)}
        >
          <option value="">Leave what each router has</option>
          {countryList().map(([code, label]) => (
            <option key={code} value={code}>
              {label}
            </option>
          ))}
        </select>
        <small>Decides which Wi-Fi channels and power are allowed.</small>
      </label>
    </Form>
  );
}

function WifiForm({ item, ...props }: FormProps & { item: Wifi }) {
  const settings = settingsOf(props.detail);
  const [wifi, setWifi] = useState(item);
  const [visible, setVisible] = useState(false);
  const set = (change: Partial<Wifi>) => setWifi({ ...wifi, ...change });
  const hadPassword = item.id !== 0 && item.security !== Security.OPEN;
  return (
    <Form
      {...props}
      title={item.id ? `Wi-Fi ${item.ssid}` : "Add Wi-Fi"}
      change={() => ({
        settings: { ...settings, wifi: put(settings.wifi, wifi) },
      })}
      remove={removal(props, settings.wifi, item, (wifi) => ({ wifi }))}
    >
      <label className="field">
        Name (SSID)
        <input
          className="input"
          required
          maxLength={32}
          autoComplete="off"
          value={wifi.ssid}
          onChange={(e) => set({ ssid: e.target.value })}
        />
      </label>
      <label className="field">
        Security
        <select
          className="input"
          value={wifi.security}
          onChange={(e) => set({ security: Number(e.target.value) })}
        >
          {SECURITY.map(([value, label]) => (
            <option key={value} value={value}>
              {label}
            </option>
          ))}
        </select>
      </label>
      {wifi.security !== Security.OPEN && (
        <div className="field">
          <label htmlFor="wifi-password">Password</label>
          <div className="form-password">
            <input
              id="wifi-password"
              className="input"
              type={visible ? "text" : "password"}
              autoComplete="new-password"
              required={!hadPassword}
              minLength={8}
              maxLength={63}
              placeholder={hadPassword ? "Unchanged" : ""}
              value={wifi.password}
              onChange={(e) => set({ password: e.target.value })}
            />
            <button
              type="button"
              className="button"
              aria-label={visible ? "Hide password" : "Show password"}
              onClick={() => setVisible(!visible)}
            >
              {visible ? "Hide" : "Show"}
            </button>
          </div>
        </div>
      )}
      <fieldset className="form-checks">
        <legend>Bands</legend>
        {BANDS.map(([band, label]) => (
          <label key={band} className="check">
            <input
              type="checkbox"
              checked={wifi.bands.includes(band)}
              onChange={(e) =>
                set({
                  bands: e.target.checked
                    ? [...wifi.bands, band]
                    : wifi.bands.filter((b) => b !== band),
                })
              }
            />
            {label}
          </label>
        ))}
      </fieldset>
      <label className="field">
        Network
        <select
          className="input"
          value={wifi.network}
          onChange={(e) => set({ network: Number(e.target.value) })}
        >
          <option value={0}>LAN</option>
          {settings.networks.map((n) => (
            <option key={n.id} value={n.id}>
              {n.name}
            </option>
          ))}
        </select>
      </label>
      <Check
        label="Devices cannot reach each other"
        checked={wifi.isolate}
        onChange={(isolate) => set({ isolate })}
      />
      <Check
        label="Hide the name"
        checked={wifi.hidden}
        onChange={(hidden) => set({ hidden })}
      />
      <Check
        label="Turned off"
        checked={wifi.disabled}
        onChange={(disabled) => set({ disabled })}
      />
    </Form>
  );
}

function Check({
  label,
  checked,
  onChange,
}: {
  label: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <label className="check">
      <input
        type="checkbox"
        checked={checked}
        onChange={(e) => onChange(e.target.checked)}
      />
      {label}
    </label>
  );
}

function NetworkForm({ item, ...props }: FormProps & { item: Network }) {
  const settings = settingsOf(props.detail);
  const [network, setNetwork] = useState(item);
  const set = (change: Partial<Network>) =>
    setNetwork({ ...network, ...change });
  return (
    <Form
      {...props}
      title={item.id ? `Network ${item.name}` : "Add network"}
      change={() => ({
        settings: { ...settings, networks: put(settings.networks, network) },
      })}
      remove={removal(props, settings.networks, item, (networks) => ({
        networks,
      }))}
    >
      <label className="field">
        Name
        <input
          className="input"
          required
          maxLength={32}
          placeholder="Guests"
          value={network.name}
          onChange={(e) => set({ name: e.target.value })}
        />
      </label>
      <label className="field">
        Address of the gateway
        <input
          className="input"
          required
          value={network.address}
          onChange={(e) => set({ address: e.target.value })}
        />
        <small>
          With the size of the network, such as 10.0.20.1/24. Devices get
          addresses from it automatically.
        </small>
      </label>
      <label className="field">
        VLAN
        <input
          className="input"
          type="number"
          required
          min={2}
          max={4094}
          value={network.vlan || ""}
          onChange={(e) => set({ vlan: Number(e.target.value) })}
        />
        <small>
          Routers and access points carry this network to each other on the LAN
          cable with this number. Switches in between have to let it through.
        </small>
      </label>
      <Check
        label="Can reach the LAN and the router itself"
        checked={network.reachesLan}
        onChange={(reachesLan) => set({ reachesLan })}
      />
    </Form>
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
    <Form
      {...props}
      title={item.id ? `Address of ${item.name}` : "Add fixed address"}
      change={() => ({
        settings: {
          ...settings,
          reservations: put(settings.reservations, entry),
        },
      })}
      remove={removal(props, settings.reservations, item, (reservations) => ({
        reservations,
      }))}
    >
      <label className="field">
        Name
        <input
          className="input"
          required
          maxLength={63}
          placeholder="printer"
          value={entry.name}
          onChange={(e) => set({ name: e.target.value })}
        />
      </label>
      <label className="field">
        MAC address
        <input
          className="input"
          required
          placeholder="02:00:00:aa:bb:cc"
          value={entry.mac}
          onChange={(e) => set({ mac: e.target.value })}
        />
      </label>
      <label className="field">
        IP address
        <input
          className="input"
          required
          placeholder="192.168.1.20"
          value={entry.ip}
          onChange={(e) => set({ ip: e.target.value })}
        />
      </label>
    </Form>
  );
}
