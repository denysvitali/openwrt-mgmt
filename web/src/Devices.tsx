import { useId, useRef, useState } from "react";
import {
  AgentUpdate,
  type Device,
  type Site,
  type Summary,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import { AgentBadge } from "./Agent";
import type { Act } from "./App";
import * as api from "./api";
import "./Devices.css";
import { bitRate, percent } from "./format";
import { ConfigBadge } from "./Review";
import { Dialog, ErrorNotice, Icon, Key, nameOf, useAction } from "./ui";

const ALL = { label: "All", tone: "", test: (_: Device) => true };
const FILTERS = [
  ALL,
  { label: "Online", tone: "good", test: (d: Device) => d.online },
  { label: "Offline", tone: "bad", test: (d: Device) => !d.online },
  { label: "Needs update", tone: "warn", test: (d: Device) => d.vulnerable },
];

function ago(seconds: number) {
  if (seconds < 120) return "less than 2 minutes ago";
  if (seconds < 7200) return `${Math.floor(seconds / 60)} minutes ago`;
  if (seconds < 172_800) return `${Math.floor(seconds / 3600)} hours ago`;
  return `${Math.floor(seconds / 86_400)} days ago`;
}

function matches(device: Device, search: string) {
  const text = search.trim().toLowerCase();
  return (
    [device.hostname, device.model, device.openwrtTarget].some((value) =>
      value.toLowerCase().includes(text),
    ) || device.fingerprint.includes(text.replace(/\s/g, ""))
  );
}

export function Devices({
  devices,
  sites,
  act,
  onAddRouter,
}: {
  devices: Device[];
  sites: Site[];
  act: Act;
  onAddRouter: () => void;
}) {
  const [filter, setFilter] = useState(ALL);
  const [search, setSearch] = useState("");
  const [chosenSite, setSite] = useState("");
  // An id, so the dialog goes away with its router, whoever removed it.
  const [removing, setRemoving] = useState<bigint>();
  const searchInput = useRef<HTMLInputElement>(null);

  const pending = devices.filter((d) => !d.approved);
  const approved = devices.filter((d) => d.approved);
  const site = sites.some((s) => s.name === chosenSite) ? chosenSite : "";
  const found = approved.filter(
    (d) => (!site || d.site === site) && matches(d, search),
  );
  const shown = found.filter(filter.test);
  const target = devices.find((d) => d.id === removing);
  function clear() {
    setFilter(ALL);
    setSearch("");
    setSite("");
    searchInput.current?.focus();
  }

  return (
    <div className="devices">
      <header className="devices-header">
        <h1>Routers</h1>
        {devices.length > 0 && (
          <button
            type="button"
            className="button primary edits"
            onClick={onAddRouter}
          >
            <Icon name="plus" />
            Add router
          </button>
        )}
      </header>

      {pending.length > 0 && (
        <section
          className="card devices-pending"
          aria-labelledby="devices-pending"
        >
          <header>
            <h2 id="devices-pending">Waiting for approval</h2>
            <span className="badge warn">{pending.length}</span>
            <p className="muted">
              Approve only routers that you added yourself.
            </p>
          </header>
          <ul>
            {pending.map((device) => (
              <Pending
                key={device.id}
                device={device}
                act={act}
                onReject={() => setRemoving(device.id)}
              />
            ))}
          </ul>
        </section>
      )}

      {devices.length === 0 && (
        <div className="card empty">
          <Icon name={sites.length ? "router" : "site"} />
          <h2>{sites.length ? "No routers yet" : "Add a site first"}</h2>
          <p>
            {sites.length
              ? "Add your first router to see its status here."
              : "A site is a place with routers, such as your home. Every router belongs to one."}
          </p>
          {sites.length ? (
            <button
              type="button"
              className="button primary edits"
              onClick={onAddRouter}
            >
              <Icon name="plus" />
              Add router
            </button>
          ) : (
            <a className="button primary" href="#sites">
              Go to sites
            </a>
          )}
        </div>
      )}

      {approved.length > 0 && (
        <section className="card devices-list" aria-label="Approved routers">
          <div className="devices-toolbar">
            <fieldset className="devices-filters">
              <legend className="visually-hidden">Filter by status</legend>
              {FILTERS.map((f) => {
                const count = found.filter(f.test).length;
                return (
                  <button
                    key={f.label}
                    type="button"
                    aria-pressed={f === filter}
                    onClick={() => setFilter(f)}
                  >
                    {f.label}{" "}
                    <span className={`devices-count ${count ? f.tone : ""}`}>
                      {count}
                    </span>
                  </button>
                );
              })}
            </fieldset>
            <div className="devices-search">
              <Icon name="search" />
              <input
                ref={searchInput}
                type="search"
                className="input"
                aria-label="Search by name, model, key or target"
                placeholder="Search routers"
                value={search}
                onChange={(event) => setSearch(event.target.value)}
              />
            </div>
            {sites.length > 1 && (
              <select
                className="input devices-site"
                aria-label="Site"
                value={site}
                onChange={(event) => setSite(event.target.value)}
              >
                <option value="">All sites</option>
                {sites.map((s) => (
                  // Without a value, repeated spaces in the name would be lost.
                  <option key={s.id} value={s.name}>
                    {s.name}
                  </option>
                ))}
              </select>
            )}
          </div>
          <p className="visually-hidden" role="status">
            {shown.length} of {approved.length} routers shown
          </p>
          {shown.length > 0 ? (
            <table className="devices-table">
              <thead>
                <tr>
                  <th>Router</th>
                  <th>Status</th>
                  <th>Site</th>
                  <th>OpenWrt</th>
                  <th>Agent</th>
                  <th>Key</th>
                  <th>
                    <span className="visually-hidden">Actions</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {shown.map((device) => (
                  <Row
                    key={device.id}
                    device={device}
                    onRemove={() => setRemoving(device.id)}
                  />
                ))}
              </tbody>
            </table>
          ) : (
            <div className="empty">
              <Icon name="search" />
              <h2>No matching routers</h2>
              <button type="button" className="button" onClick={clear}>
                Clear filters
              </button>
            </div>
          )}
        </section>
      )}

      {target && (
        <Remove
          key={target.id}
          device={target}
          act={act}
          onClose={() => setRemoving(undefined)}
        />
      )}
    </div>
  );
}

function Pending({
  device,
  act,
  onReject,
}: {
  device: Device;
  act: Act;
  onReject: () => void;
}) {
  const { busy, error, run } = useAction();
  const name = nameOf(device);
  const keyId = useId();
  return (
    <li>
      <div>
        <strong>{name}</strong>
        <p className="muted">{device.model || "Unknown model"}</p>
      </div>
      <dl>
        <div>
          <dt>Site</dt>
          <dd>{device.site}</dd>
        </div>
        <div>
          <dt>Key</dt>
          <dd className="devices-pending-key">
            <Key id={keyId} value={device.fingerprint} />
          </dd>
        </div>
      </dl>
      <div className="devices-actions edits">
        <button
          type="button"
          className="button"
          aria-label={`Reject ${name}`}
          aria-describedby={keyId}
          aria-disabled={busy}
          onClick={() => busy || onReject()}
        >
          Reject
        </button>
        <button
          type="button"
          className="button primary"
          aria-label={`Approve ${name}`}
          aria-describedby={keyId}
          aria-disabled={busy}
          onClick={() => run(() => act(() => api.approve(device.id)))}
        >
          <Icon name="check" />
          Approve
        </button>
      </div>
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </li>
  );
}

function Row({ device, onRemove }: { device: Device; onRemove: () => void }) {
  return (
    <tr className={device.online ? undefined : "devices-offline"}>
      <td>
        <a href={`#routers/${device.id}`}>{nameOf(device)}</a>
        <small>{device.model || "Unknown model"}</small>
        {device.summary && <Facts summary={device.summary} />}
      </td>
      <td>
        <span className={`badge dot ${device.online ? "good" : "bad"}`}>
          {device.online ? "Online" : "Offline"}
        </span>
        {device.agentUpdate !== AgentUpdate.MANUAL && (
          <ConfigBadge device={device} />
        )}
        <AgentBadge device={device} />
        {!device.online && <small>Seen {ago(device.secondsSinceSeen)}</small>}
      </td>
      <td data-label="Site">
        <a href={`#sites/${device.siteId}`}>{device.site}</a>
      </td>
      <td data-label="OpenWrt">
        {device.openwrtRelease || "Unknown"}
        <small>{device.openwrtTarget}</small>
        {device.vulnerable && (
          <div className="devices-vulnerable">
            <span className="badge warn">
              <Icon name="alert" />
              Needs update
            </span>
            <small>Security hole, fixed in 25.12.7</small>
          </div>
        )}
      </td>
      <td data-label="Agent">{device.agentVersion || "Unknown"}</td>
      <td data-label="Key">
        <Key value={device.fingerprint} />
      </td>
      <td>
        <button
          type="button"
          className="button ghost square edits"
          aria-label={`Remove ${nameOf(device)}`}
          title="Remove"
          onClick={onRemove}
        >
          <Icon name="trash" />
        </button>
      </td>
    </tr>
  );
}

function Facts({ summary }: { summary: Summary }) {
  const { cpu, temperature, receivedPerSec, sentPerSec } = summary;
  const facts = [
    cpu !== undefined && `CPU ${percent(cpu)}`,
    `Memory ${percent(summary.memoryUsed / summary.memoryTotal)}`,
    temperature !== undefined && `${Math.round(temperature)} °C`,
    `${summary.wifiClients} Wi-Fi ${summary.wifiClients === 1 ? "client" : "clients"}`,
    receivedPerSec !== undefined && `↓ ${bitRate(receivedPerSec)}`,
    sentPerSec !== undefined && `↑ ${bitRate(sentPerSec)}`,
  ];
  return (
    <small className="devices-facts">
      {facts
        .filter((fact) => fact !== false)
        .map((fact) => (
          <span key={fact}>{fact}</span>
        ))}
    </small>
  );
}

function Remove({
  device,
  act,
  onClose,
}: {
  device: Device;
  act: Act;
  onClose: () => void;
}) {
  const { busy, error, run } = useAction();
  const verb = device.approved ? "Remove" : "Reject";
  const close = () => busy || onClose();
  async function remove() {
    if (await run(() => act(() => api.remove(device.id)))) onClose();
  }
  return (
    <Dialog title={`${verb} router?`} onClose={close}>
      <div className="devices-target">
        <strong>{nameOf(device)}</strong>
        <p className="muted">{device.site}</p>
        <Key value={device.fingerprint} />
      </div>
      <p>
        The router keeps its current config. To manage it here again, you have
        to add it with a new token.
      </p>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      <div className="dialog-actions">
        <button
          type="button"
          className="button"
          aria-disabled={busy}
          onClick={close}
        >
          Cancel
        </button>
        <button
          type="button"
          className="button danger"
          aria-disabled={busy}
          onClick={remove}
        >
          {verb} router
        </button>
      </div>
    </Dialog>
  );
}
