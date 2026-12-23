import { useState } from "react";
import {
  AgentUpdate,
  AgentUpdateStep,
  type Device,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import "./Agent.css";
import { Code, ErrorNotice, Icon, useAction } from "./ui";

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

const STEPS = {
  [AgentUpdateStep.UNSPECIFIED]: "Working on it",
  [AgentUpdateStep.SAVING_CURRENT]: "Keeping a copy of the current version",
  [AgentUpdateStep.DOWNLOADING]: "Downloading the new version",
  [AgentUpdateStep.INSTALLING]: "Installing",
  [AgentUpdateStep.RESTARTING]: "Waiting for the new version to connect",
};
const LAST = AgentUpdateStep.RESTARTING;

function Progress({ step }: { step: AgentUpdateStep }) {
  const known = step !== AgentUpdateStep.UNSPECIFIED;
  return (
    <div className="agent-progress">
      <p role="status">
        {STEPS[step]}
        {known && (
          <span className="muted">
            {" "}
            (step {step} of {LAST})
          </span>
        )}
      </p>
      <progress
        aria-label="Agent update"
        max={LAST}
        // Half a step ahead: the current one is under way. Without a value, it
        // shows that something happens, but not how far it is.
        value={known ? step - 0.5 : undefined}
      />
    </div>
  );
}

/** Nothing if the agent is up to date, unless that just happened. */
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
  const [wasRunning, setWasRunning] = useState(false);
  if (agentUpdate === AgentUpdate.RUNNING && !wasRunning) setWasRunning(true);
  if (agentUpdate === AgentUpdate.UNSPECIFIED)
    return (
      wasRunning && (
        <div className="card agent-done" role="status">
          <Icon name="check" />
          The agent was updated to {agentVersion}.
        </div>
      )
    );
  const canStart = [AgentUpdate.AVAILABLE, AgentUpdate.FAILED].includes(
    agentUpdate,
  );
  return (
    <div className="card detail-banner">
      <div>
        <p>
          <AgentBadge device={device} /> From {agentVersion || "an old version"}{" "}
          to {latest}.{" "}
          {agentUpdate === AgentUpdate.FAILED &&
            `The router still has the old version: ${agentUpdateMessage}`}
          {agentUpdate === AgentUpdate.RUNNING &&
            "The router goes back to the old version if the new one does not work."}
          {agentUpdate === AgentUpdate.REQUESTED &&
            "It starts once the router is online."}
        </p>
        {agentUpdate === AgentUpdate.RUNNING && (
          <Progress step={device.agentUpdateStep} />
        )}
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
