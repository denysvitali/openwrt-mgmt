import {
  Alert,
  Badge,
  Button,
  Group,
  Progress,
  Stack,
  Text,
} from "@mantine/core";
import { IconCheck, IconDownload } from "@tabler/icons-react";
import { useState } from "react";
import {
  AgentUpdate,
  AgentUpdateStep,
  type Device,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import { News } from "./announce";
import * as api from "./api";
import { Code, ErrorNotice, useAction } from "./ui";

const RELEASES = "https://github.com/denysvitali/openwrt-mgmt/releases";

/** For a shell on the router. Picks the package for its architecture. */
export const installCommand = (version: string) =>
  `wget -O /tmp/agent.apk "${RELEASES}/download/v${version}/openwrt-mgmt-agent-${version}-r1-$(cat /etc/apk/arch).apk" && apk add --allow-untrusted /tmp/agent.apk`;

/** The same for OpenWrt before 25.12, which has another package manager. */
export const oldInstallCommand = (version: string) =>
  `. /etc/openwrt_release; wget -O /tmp/agent.ipk "${RELEASES}/download/v${version}/openwrt-mgmt-agent-${version}-r1-$DISTRIB_ARCH.ipk" && opkg install /tmp/agent.ipk`;

const BADGES = {
  [AgentUpdate.UNSPECIFIED]: undefined,
  [AgentUpdate.AVAILABLE]: ["blue", "Agent update"],
  [AgentUpdate.MANUAL]: ["orange", "Update the agent"],
  [AgentUpdate.REQUESTED]: ["gray", "Agent update waiting"],
  [AgentUpdate.RUNNING]: ["blue", "Updating agent…"],
  [AgentUpdate.FAILED]: ["red", "Agent update failed"],
  [AgentUpdate.SILENT]: ["red", "Did not come back after the update"],
};

export function AgentBadge({ device }: { device: Device }) {
  const badge = BADGES[device.agentUpdate];
  return badge && <Badge color={badge[0]}>{badge[1]}</Badge>;
}

const STEPS = {
  [AgentUpdateStep.UNSPECIFIED]: "Working on it",
  [AgentUpdateStep.SAVING_CURRENT]: "Keeping a copy of the current version",
  [AgentUpdateStep.DOWNLOADING]: "Downloading the new version",
  [AgentUpdateStep.INSTALLING]: "Installing",
  [AgentUpdateStep.RESTARTING]: "Waiting for the new version to connect",
};
const LAST = AgentUpdateStep.RESTARTING;

function Steps({ step }: { step: AgentUpdateStep }) {
  const known = step !== AgentUpdateStep.UNSPECIFIED;
  return (
    <Stack gap={6}>
      <Text size="sm" role="status">
        {STEPS[step]}
        {known && ` (step ${step} of ${LAST})`}
      </Text>
      <Progress
        aria-label="Agent update"
        // Half a step ahead: the current one is under way.
        value={known ? ((step - 0.5) / LAST) * 100 : 100}
        animated
      />
    </Stack>
  );
}

/** Nothing if the agent is up to date, unless that just happened. */
export function AgentNotice({ device, act }: { device: Device; act: Act }) {
  const { busy, error, run } = useAction();
  const { agentUpdate, agentVersion, agentUpdateMessage, newAgent } = device;
  const [wasRunning, setWasRunning] = useState(false);
  if (agentUpdate === AgentUpdate.RUNNING && !wasRunning) setWasRunning(true);
  if (agentUpdate === AgentUpdate.UNSPECIFIED)
    return (
      wasRunning && (
        <Alert color="green" icon={<IconCheck size={20} />}>
          <News text={`The agent was updated to ${agentVersion}.`} />
        </Alert>
      )
    );
  const canStart = [AgentUpdate.AVAILABLE, AgentUpdate.FAILED].includes(
    agentUpdate,
  );
  const [color, title] = BADGES[agentUpdate] ?? [];
  return (
    <Alert
      color={color}
      // The others only say what could be done.
      title={color === "red" && title ? <News text={title} /> : title}
      icon={<IconDownload size={20} />}
    >
      <Stack gap="sm">
        <Text size="sm">
          From {agentVersion || "an old version"} to {newAgent}.{" "}
          {agentUpdate === AgentUpdate.FAILED &&
            `The router still has the old version: ${agentUpdateMessage}`}
          {agentUpdate === AgentUpdate.SILENT &&
            "The router was not seen since it was told to update. Until it is back or removed, the others only update if you start it on their pages."}
          {agentUpdate === AgentUpdate.RUNNING &&
            "The router goes back to the old version if the new one does not work."}
          {agentUpdate === AgentUpdate.REQUESTED &&
            "It starts once the router is online."}
          {agentUpdate === AgentUpdate.MANUAL &&
            "This version cannot update itself yet. Run this on the router once. Its settings stay, and from then on it updates from here."}
        </Text>
        {agentUpdate === AgentUpdate.RUNNING && (
          <Steps step={device.agentUpdateStep} />
        )}
        {agentUpdate === AgentUpdate.MANUAL && (
          <Code label="Update command" text={installCommand(newAgent)} />
        )}
        {error && <ErrorNotice>{error}</ErrorNotice>}
        {canStart && (
          <Group>
            <Button
              className="edits"
              size="xs"
              loading={busy}
              onClick={() => run(() => act(() => api.updateAgent(device.id)))}
            >
              {agentUpdate === AgentUpdate.FAILED ? "Try again" : "Update now"}
            </Button>
          </Group>
        )}
      </Stack>
    </Alert>
  );
}
