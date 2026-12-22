import { create } from "@bufbuild/protobuf";
import { type SubmitEvent, useState } from "react";
import {
  type Option,
  type Report,
  ReportSchema,
} from "../gen/openwrt_mgmt/agent/v1/agent_pb";
import {
  AgentUpdate,
  ConfigState,
  type Device,
  type Revision,
  RevisionState,
  type SiteDetail,
  type Summary,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import {
  type DeviceSettings,
  DeviceSettingsSchema,
  type Radio,
  RadioSchema,
  type Reservation,
  ReservationSchema,
} from "../gen/openwrt_mgmt/settings/v1/settings_pb";
import { AgentNotice } from "./Agent";
import type { Act } from "./App";
import * as api from "./api";
import { Charts } from "./Charts";
import { bitRate, bytes, duration, percent } from "./format";
import { ConfigBadge, Diff, needsReview, Review } from "./Review";
import "./Router.css";
import { ReservationForm } from "./Site";
import { Dialog, ErrorNotice, nameOf, useAction, useLoad } from "./ui";

export function Router({
  device,
  loadedAt,
  latest,
  act,
}: {
  device: Device;
  /** When the device list was loaded. The details are loaded with it. */
  loadedAt?: Date;
  latest: string;
  act: Act;
}) {
  const { data, error, reload } = useLoad(
    () => api.device(device.id),
    [device.id, loadedAt],
  );
  const [reviewing, setReviewing] = useState(false);
  const { busy, error: cancelError, run } = useAction();
  const report = data?.report ?? create(ReportSchema);

  return (
    <div className="detail">
      <header className="detail-header">
        <div>
          <a href="#routers">Routers</a>
          <h1>{nameOf(device)}</h1>
          <p className="router-facts">
            <span className={`badge dot ${device.online ? "good" : "bad"}`}>
              {device.online ? "Online" : "Offline"}
            </span>
            <a href={`#sites/${device.siteId}`}>{device.site}</a>
            <span>{device.model || "Unknown model"}</span>
            <span>OpenWrt {device.openwrtRelease || "unknown"}</span>
            <span>Agent {device.agentVersion || "unknown"}</span>
          </p>
        </div>
      </header>
      {error && <ErrorNotice>{error}</ErrorNotice>}

      {device.agentUpdate !== AgentUpdate.MANUAL &&
        (needsReview(device) || device.config !== ConfigState.UNSPECIFIED) && (
          <div className="card detail-banner">
            <p>
              <ConfigBadge device={device} />{" "}
              {device.configMessage ||
                (device.localChanges > 0
                  ? "Managed settings were edited on the router."
                  : EXPLANATIONS[device.config])}
            </p>
            {[ConfigState.QUEUED, ConfigState.SENT].includes(device.config) && (
              <button
                type="button"
                className="button edits"
                aria-disabled={busy}
                onClick={() => run(() => act(() => api.cancel(device.id)))}
              >
                Cancel
              </button>
            )}
            {needsReview(device) && device.config !== ConfigState.BLOCKED && (
              <button
                type="button"
                className="button primary edits"
                onClick={() => setReviewing(true)}
              >
                Review changes
              </button>
            )}
          </div>
        )}
      {cancelError && <ErrorNotice>{cancelError}</ErrorNotice>}

      <AgentNotice device={device} latest={latest} act={act} />
      {device.summary && <Health summary={device.summary} />}
      <Charts
        device={device.id}
        uplink={report.uplinkDevice}
        loadedAt={loadedAt}
      />
      {data && (
        <Settings
          // Starts over with what was saved, also by someone else.
          key={JSON.stringify(data.settings, (k, v) =>
            k === "$typeName" ? undefined : v,
          )}
          device={device}
          settings={data.settings ?? create(DeviceSettingsSchema)}
          report={report}
          act={act}
          onSaved={reload}
        />
      )}
      {device.online && <Clients device={device} report={report} act={act} />}
      {data && data.revisions.length > 0 && (
        <History device={device} revisions={data.revisions} act={act} />
      )}
      {reviewing && (
        <Review
          site={device.siteId}
          only={device.id}
          act={act}
          onClose={() => setReviewing(false)}
        />
      )}
    </div>
  );
}

const EXPLANATIONS: Record<ConfigState, string> = {
  [ConfigState.UNSPECIFIED]: "",
  [ConfigState.CHANGED]: "This router differs from its settings.",
  [ConfigState.QUEUED]:
    "It starts once this router is online and the first router of the group works.",
  [ConfigState.SENT]:
    "The router tests the new config and goes back if it loses contact.",
  [ConfigState.FAILED]: "The router kept its old config.",
  [ConfigState.BLOCKED]: "",
};

function Health({ summary }: { summary: Summary }) {
  const { cpu, temperature, receivedPerSec, sentPerSec } = summary;
  const facts = [
    ["Processor", cpu === undefined ? "–" : percent(cpu)],
    [
      "Memory",
      `${percent(summary.memoryUsed / summary.memoryTotal)} of ${bytes(summary.memoryTotal)}`,
    ],
    [
      "Temperature",
      temperature === undefined ? "No sensor" : `${Math.round(temperature)} °C`,
    ],
    ["Wi-Fi clients", summary.wifiClients],
    ["Download", receivedPerSec === undefined ? "–" : bitRate(receivedPerSec)],
    ["Upload", sentPerSec === undefined ? "–" : bitRate(sentPerSec)],
    ["Running for", duration(summary.uptimeSecs)],
  ];
  return (
    <dl className="card router-health">
      {facts.map(([label, value]) => (
        <div key={label}>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>
      ))}
    </dl>
  );
}

const scalar = (options: Option[], name: string) => {
  const value = options.find((o) => o.name === name)?.value;
  return value?.case === "scalar" ? value.value : "";
};

const BANDS: Record<string, { name: string; channels: number[] }> = {
  "2g": {
    name: "2.4 GHz",
    channels: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13],
  },
  "5g": {
    name: "5 GHz",
    channels: [
      36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128,
      132, 136, 140, 144, 149, 153, 157, 161, 165,
    ],
  },
  "6g": {
    name: "6 GHz",
    channels: Array.from({ length: 15 }, (_, i) => 5 + 16 * i),
  },
};
const WIDTHS: Record<string, number[]> = {
  "2g": [20, 40],
  "5g": [20, 40, 80, 160],
  "6g": [20, 40, 80, 160, 320],
};

function Settings({
  device,
  settings,
  report,
  act,
  onSaved,
}: {
  device: Device;
  settings: DeviceSettings;
  report: Report;
  act: Act;
  onSaved: () => void;
}) {
  const [draft, setDraft] = useState(settings);
  const { busy, error, run } = useAction();
  const radios = report.radios.filter((r) => BANDS[scalar(r.options, "band")]);

  function setRadio(name: string, change: Partial<Radio>) {
    const old = draft.radios.find((r) => r.name === name);
    const radio = { ...(old ?? create(RadioSchema, { name })), ...change };
    const others = draft.radios.filter((r) => r.name !== name);
    setDraft({ ...draft, radios: [...others, radio] });
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (await run(() => act(() => api.saveDevice(device.id, draft)))) onSaved();
  }

  return (
    <form className="card detail-section" onSubmit={save}>
      <header>
        <h2>Settings</h2>
      </header>
      <div className="router-form">
        <label className="field">
          Role
          <select
            className="input"
            value={draft.accessPoint ? "ap" : "gateway"}
            onChange={(e) =>
              setDraft({ ...draft, accessPoint: e.target.value === "ap" })
            }
          >
            <option value="gateway">Gateway</option>
            <option value="ap">Access point</option>
          </select>
          <small>
            The gateway connects the site to the internet and hands out
            addresses. This decides what it gets from the site, it does not
            change its LAN.
          </small>
        </label>
        <label className="check">
          <input
            type="checkbox"
            checked={!draft.withoutWifi}
            onChange={(e) =>
              setDraft({ ...draft, withoutWifi: !e.target.checked })
            }
          />
          Use the site's Wi-Fi networks
        </label>
        {radios.map(({ name, options }) => {
          const key = scalar(options, "band");
          const band = BANDS[key];
          const radio = draft.radios.find((r) => r.name === name);
          const channel = radio?.channel ?? "";
          const width = radio?.width ?? 0;
          return (
            <fieldset key={name} className="router-radio">
              <legend>
                {band?.name} <span className="muted">{name}</span>
              </legend>
              <label className="field">
                Channel
                <select
                  className="input"
                  value={channel}
                  onChange={(e) => setRadio(name, { channel: e.target.value })}
                >
                  <option value="">
                    Keep ({scalar(options, "channel") || "auto"})
                  </option>
                  <option value="auto">Automatic</option>
                  {band?.channels.map((c) => (
                    <option key={c}>{c}</option>
                  ))}
                </select>
              </label>
              <label className="field">
                Width
                <select
                  className="input"
                  value={width}
                  onChange={(e) =>
                    setRadio(name, { width: Number(e.target.value) })
                  }
                >
                  <option value={0}>
                    Keep ({scalar(options, "htmode") || "default"})
                  </option>
                  {WIDTHS[key]?.map((w) => (
                    <option key={w} value={w}>
                      {w} MHz
                    </option>
                  ))}
                </select>
              </label>
              <label className="check">
                <input
                  type="checkbox"
                  checked={radio?.disabled ?? false}
                  onChange={(e) =>
                    setRadio(name, { disabled: e.target.checked })
                  }
                />
                Turn off
              </label>
            </fieldset>
          );
        })}
        {error && <ErrorNotice>{error}</ErrorNotice>}
        <div className="dialog-actions">
          <button
            type="submit"
            className="button primary edits"
            aria-disabled={busy || draft === settings}
          >
            {busy ? "Saving…" : "Save"}
          </button>
        </div>
      </div>
    </form>
  );
}

function Clients({
  device,
  report,
  act,
}: {
  device: Device;
  report: Report;
  act: Act;
}) {
  const [reserving, setReserving] = useState<{
    detail: SiteDetail;
    item: Reservation;
  }>();
  const { error, run } = useAction();
  const leases = new Map(report.leases.map((l) => [l.mac.toLowerCase(), l]));
  const wireless = report.accessPoints.flatMap((ap) =>
    ap.stations.map((station) => ({ ap, station })),
  );
  const seen = new Set(wireless.map(({ station }) => station.mac));
  const rows = [
    ...wireless.map(({ ap, station }) => ({
      mac: station.mac,
      via: `${ap.ssid}, ${band(ap.frequencyMhz)}`,
      signal: `${station.signalDbm} dBm`,
      // The router's side is the other way around.
      traffic: `↓ ${bytes(Number(station.txBytes))} ↑ ${bytes(Number(station.rxBytes))}`,
    })),
    ...report.leases
      .filter((l) => !seen.has(l.mac.toLowerCase()))
      .map((l) => ({ mac: l.mac, via: "", signal: "", traffic: "" })),
  ].map((row) => ({ ...row, lease: leases.get(row.mac.toLowerCase()) }));

  function reserve(mac: string, ip: string, hostname: string) {
    // What the server accepts as a name.
    const name = hostname.replace(/[^A-Za-z0-9-]/g, "-").replace(/^-+/, "");
    run(async () => {
      const detail = await api.site(device.siteId);
      if (detail.unavailable) throw new Error(detail.unavailable);
      const known = detail.settings?.reservations.find(
        (r) => r.mac === mac.toLowerCase(),
      );
      const item = known ?? create(ReservationSchema, { name, mac, ip });
      setReserving({ detail, item });
    });
  }

  return (
    <section className="card detail-section">
      <header>
        <h2>Clients</h2>
      </header>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {rows.length === 0 && (
        <p className="muted">No clients. The list is updated every minute.</p>
      )}
      <ul>
        {rows.map(({ mac, via, signal, traffic, lease }) => (
          <li key={mac}>
            <strong>{lease?.hostname || mac}</strong>
            <div className="router-client">
              <span>{lease?.ip}</span>
              <span>{via || "Has an address"}</span>
              <span>{signal}</span>
              <span>{traffic}</span>
            </div>
            <button
              type="button"
              className="button ghost edits"
              disabled={!lease}
              aria-label={`Fix the address of ${lease?.hostname || mac}`}
              onClick={() => lease && reserve(mac, lease.ip, lease.hostname)}
            >
              Fix address
            </button>
          </li>
        ))}
      </ul>
      {reserving && (
        <ReservationForm
          id={device.siteId}
          detail={reserving.detail}
          item={reserving.item}
          act={act}
          onClose={() => setReserving(undefined)}
          onSaved={() => setReserving(undefined)}
        />
      )}
    </section>
  );
}

function band(mhz: number) {
  if (mhz < 3000) return "2.4 GHz";
  return mhz < 5925 ? "5 GHz" : "6 GHz";
}

const STATES: Record<RevisionState, [string, string]> = {
  [RevisionState.UNSPECIFIED]: ["", "Unknown"],
  [RevisionState.QUEUED]: ["", "Waiting"],
  [RevisionState.SENT]: ["", "Applying…"],
  [RevisionState.APPLIED]: ["good", "Applied"],
  [RevisionState.FAILED]: ["bad", "Failed"],
  [RevisionState.CANCELLED]: ["", "Cancelled"],
  [RevisionState.SUPERSEDED]: ["", "Replaced"],
};

function History({
  device,
  revisions,
  act,
}: {
  device: Device;
  revisions: Revision[];
  act: Act;
}) {
  const [shown, setShown] = useState<bigint>();
  const [all, setAll] = useState(false);
  const current = revisions.find((r) => r.state === RevisionState.APPLIED);
  return (
    <section className="card detail-section">
      <header>
        <h2>History</h2>
      </header>
      <ul>
        {(all ? revisions : revisions.slice(0, 5)).map((revision) => {
          const [tone, label] = STATES[revision.state];
          const when = new Date(Number(revision.createdAt) * 1000);
          return (
            <li key={revision.number}>
              <strong>
                {when.toLocaleString([], {
                  dateStyle: "medium",
                  timeStyle: "short",
                })}
              </strong>
              <div className="site-facts">
                {revision.author && <span>{revision.author}</span>}
                {revision.reason && <span>{revision.reason}</span>}
                <span className={`badge ${tone}`}>
                  {revision === current ? "On the router" : label}
                </span>
              </div>
              {revision !== current && (
                <button
                  type="button"
                  className="button ghost"
                  aria-label={`Compare revision ${revision.number}`}
                  onClick={() => setShown(revision.number)}
                >
                  Compare
                </button>
              )}
            </li>
          );
        })}
      </ul>
      {!all && revisions.length > 5 && (
        <button
          type="button"
          className="button ghost router-more"
          onClick={() => setAll(true)}
        >
          Show all {revisions.length}
        </button>
      )}
      {shown !== undefined && (
        <Restore
          device={device}
          number={shown}
          act={act}
          onClose={() => setShown(undefined)}
        />
      )}
    </section>
  );
}

function Restore({
  device,
  number,
  act,
  onClose,
}: {
  device: Device;
  number: bigint;
  act: Act;
  onClose: () => void;
}) {
  const { data, error } = useLoad(() => api.revision(device.id, number), []);
  const { busy, error: failed, run } = useAction();
  const close = () => busy || onClose();
  return (
    <Dialog title={`Revision ${number}`} wide onClose={close}>
      <p>What would change on the router if you go back to this revision:</p>
      {data && <Diff lines={data.diff} />}
      {!data && !error && <p className="muted">Loading…</p>}
      <p className="muted">
        The site's settings stay as they are. Applying them later replaces this
        revision again.
      </p>
      {(error || failed) && <ErrorNotice>{error || failed}</ErrorNotice>}
      <div className="dialog-actions">
        <button
          type="button"
          className="button"
          aria-disabled={busy}
          onClick={close}
        >
          Cancel
        </button>
        {data && data.diff.length > 0 && (
          <button
            type="button"
            className="button primary edits"
            aria-disabled={busy}
            onClick={async () => {
              const restore = () => api.restore(device.id, number);
              if (await run(() => act(restore))) onClose();
            }}
          >
            {busy ? "Applying…" : "Go back to this"}
          </button>
        )}
      </div>
    </Dialog>
  );
}
