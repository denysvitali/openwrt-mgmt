import {
  AgentUpdate,
  type Device,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import { Code, ErrorNotice, useAction } from "./ui";

const RELEASES = "https://github.com/denysvitali/openwrt-mgmt/releases";

/** For a shell on the router. Picks the package for its architecture. */
export const installCommand = (version: string) =>
  `wget -O /tmp/agent.apk "${RELEASES}/download/v${version}/openwrt-mgmt-agent-${version}-r1-$(cat /etc/apk/arch).apk" && apk add --allow-untrusted /tmp/agent.apk`;

const BADGES = {
  [AgentUpdate.UNSPECIFIED]: undefined,
  [AgentUpdate.AVAILABLE]: ["", "Agent update available"],
  [AgentUpdate.MANUAL]: ["warn", "Update the agent"],
  [AgentUpdate.REQUESTED]: ["", "Agent update waiting"],
  [AgentUpdate.RUNNING]: ["", "Updating the agent…"],
  [AgentUpdate.FAILED]: ["bad", "Agent update failed"],
};

export function AgentBadge({ device }: { device: Device }) {
  const badge = BADGES[device.agentUpdate];
  return badge && <span className={`badge ${badge[0]}`}>{badge[1]}</span>;
}

/** Nothing if the agent is up to date. */
export function AgentNotice({
  device,
  latest,
  act,
}: {
  device: Device;
  latest: string;
  act: Act;
}) {
  const { busy, error, run } = useAction();
  const { agentUpdate, agentVersion, agentUpdateMessage } = device;
  if (agentUpdate === AgentUpdate.UNSPECIFIED) return null;
  const canStart = [AgentUpdate.AVAILABLE, AgentUpdate.FAILED].includes(
    agentUpdate,
  );
  return (
    <div className="card detail-banner">
      <div>
        <p>
          <AgentBadge device={device} /> From {agentVersion || "an old version"}{" "}
          to {latest}.{" "}
          {agentUpdate === AgentUpdate.FAILED && agentUpdateMessage}
          {agentUpdate === AgentUpdate.RUNNING &&
            "This takes a few minutes. The router goes back to the old version if the new one does not work."}
          {agentUpdate === AgentUpdate.REQUESTED &&
            "It starts once the router is online."}
        </p>
        {agentUpdate === AgentUpdate.MANUAL && (
          <>
            <p>
              This version cannot update itself yet. Run this on the router
              once. Its settings stay, and from then on it updates from here.
            </p>
            <Code label="Update command" text={installCommand(latest)} />
          </>
        )}
        {error && <ErrorNotice>{error}</ErrorNotice>}
      </div>
      {canStart && (
        <button
          type="button"
          className="button primary edits"
          aria-disabled={busy}
          onClick={() => run(() => act(() => api.updateAgent(device.id)))}
        >
          {agentUpdate === AgentUpdate.FAILED ? "Try again" : "Update now"}
        </button>
      )}
    </div>
  );
}
