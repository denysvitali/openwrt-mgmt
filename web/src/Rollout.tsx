import { Alert, Anchor, Progress, Stack, Text } from "@mantine/core";
import {
  IconAlertTriangle,
  IconCheck,
  IconGitCompare,
} from "@tabler/icons-react";
import { useState } from "react";
import {
  ConfigState,
  type Device,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import { nameOf } from "./ui";

const routers = (count: number) =>
  `${count} ${count === 1 ? "router" : "routers"}`;

/** What became of the changes that were applied to the routers of a site. */
export function Rollout({ devices }: { devices: Device[] }) {
  const sent = devices.filter((d) => d.config === ConfigState.SENT);
  const queued = devices.filter((d) => d.config === ConfigState.QUEUED);
  const failed = devices.filter((d) => d.config === ConfigState.FAILED);
  const running = [...sent, ...queued];

  // The server only tells what is left, so this remembers who took part.
  const [seen, setSeen] = useState({ ids: new Set<bigint>(), running: false });
  const starts = running.length > 0 && !seen.running;
  const joined = running.some((d) => !seen.ids.has(d.id));
  if (joined || seen.running !== running.length > 0)
    setSeen({
      // One that starts after the last one ended counts from zero.
      ids: new Set([...(starts ? [] : seen.ids), ...running.map((d) => d.id)]),
      running: running.length > 0,
    });

  const all = devices.filter((d) => seen.ids.has(d.id));
  const done = all.filter((d) => d.config === ConfigState.UNSPECIFIED).length;
  const cancelled = all.some((d) => d.config === ConfigState.CHANGED);
  return (
    <>
      {running.length > 0 && (
        <Alert
          color="blue"
          icon={<IconGitCompare size={20} />}
          title={`Applying changes: ${done} of ${all.length} done`}
        >
          <Stack gap="xs">
            <Text size="sm" role="status">
              {explain(sent, queued)}
            </Text>
            <Progress
              aria-label="Applying changes"
              value={(done / all.length) * 100}
            />
          </Stack>
        </Alert>
      )}
      {failed.length > 0 && (
        <Alert
          color="red"
          icon={<IconAlertTriangle size={20} />}
          title={`Apply failed on ${routers(failed.length)}`}
        >
          <Stack gap="xs">
            {failed.map((d) => (
              <Text key={d.id} size="sm">
                <Anchor href={`#routers/${d.id}`}>{nameOf(d)}</Anchor> kept its
                old config. {d.configMessage}
              </Text>
            ))}
            {running.length === 0 && cancelled && (
              <Text size="sm">
                Routers that did not start yet stay as they are.
              </Text>
            )}
          </Stack>
        </Alert>
      )}
      {running.length === 0 && all.length > 0 && done === all.length && (
        <Alert color="green" icon={<IconCheck size={20} />} role="status">
          {routers(done)} {done === 1 ? "has" : "have"} the changes.
        </Alert>
      )}
    </>
  );
}

function explain(sent: Device[], queued: Device[]) {
  const offline = queued.filter((d) => !d.online).length;
  // Those that are online only wait as long as the first one has not made it.
  const early = queued.length > offline;
  if (early && sent.length === 0)
    return offline > 0
      ? "The first router is offline. The others follow once it is back and works."
      : "Starting…";
  const [first] = sent;
  let text = "";
  if (early && first)
    text = `${nameOf(first)} goes first. The others follow once it works. `;
  else if (first)
    text = `Being tested on ${sent.map(nameOf).join(", ")}. A router that loses contact goes back to its old config. `;
  if (offline > 0)
    text += `${routers(offline)} ${offline === 1 ? "is offline and gets" : "are offline and get"} them later.`;
  return text;
}
