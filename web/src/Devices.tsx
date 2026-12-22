import type { Device } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";

function ago(seconds: number) {
  if (seconds < 120) return "just now";
  if (seconds < 7200) return `${Math.floor(seconds / 60)} minutes ago`;
  if (seconds < 172_800) return `${Math.floor(seconds / 3600)} hours ago`;
  return `${Math.floor(seconds / 86_400)} days ago`;
}

export function Devices({ devices, act }: { devices: Device[]; act: Act }) {
  if (devices.length === 0) return <p>No routers yet.</p>;
  return (
    <div className="scroll">
      <table>
        <thead>
          <tr>
            <th>Router</th>
            <th>Site</th>
            <th>Status</th>
            <th>OpenWrt</th>
            <th>Agent</th>
            <th>Actions</th>
          </tr>
        </thead>
        <tbody>
          {devices.map((device) => (
            <Row key={device.id} device={device} act={act} />
          ))}
        </tbody>
      </table>
    </div>
  );
}

function Row({ device, act }: { device: Device; act: Act }) {
  const name = device.hostname || device.fingerprint;
  function remove() {
    if (confirm(`Remove ${name}?`)) act(() => api.remove(device.id));
  }
  return (
    <tr>
      <td>
        {name}
        <small>{device.model}</small>
        <small>Key {device.fingerprint}</small>
      </td>
      <td>{device.site}</td>
      <td>
        {device.online ? (
          <span className="good">Online</span>
        ) : (
          <>
            <span className="bad">Offline</span>
            <small>Seen {ago(device.secondsSinceSeen)}</small>
          </>
        )}
        {!device.approved && <small>Waiting for approval</small>}
      </td>
      <td>
        {device.openwrtRelease}
        <small>{device.openwrtTarget}</small>
        {device.vulnerable && (
          <small className="bad">
            Update to 25.12.7: security hole in the web interface
          </small>
        )}
      </td>
      <td>{device.agentVersion}</td>
      <td>
        <div className="row">
          {!device.approved && (
            <button
              type="button"
              onClick={() => act(() => api.approve(device.id))}
            >
              Approve
            </button>
          )}
          <button type="button" className="quiet" onClick={remove}>
            Remove
          </button>
        </div>
      </td>
    </tr>
  );
}
