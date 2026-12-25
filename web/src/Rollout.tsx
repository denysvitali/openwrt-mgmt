import {
  Alert,
  Anchor,
  Button,
  Group,
  Progress,
  Stack,
  Text,
} from "@mantine/core";
import {
  IconAlertTriangle,
  IconCheck,
  IconClock,
  IconGitCompare,
  IconHistory,
} from "@tabler/icons-react";
import { useContext, useState } from "react";
import {
  ConfigState,
  type Device,
  RolloutState,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import { News } from "./announce";
import * as api from "./api";
import { dateTime, duration } from "./format";
import { Access, ErrorNotice, nameOf, useAction } from "./ui";

const routers = (count: number) =>
  `${count} ${count === 1 ? "router" : "routers"}`;

/** Whether its rollout is held until the clients of the first router are back. */
export const waitsForClients = ({ rollout }: Device) =>
  rollout?.state === RolloutState.WAITING ||
  rollout?.state === RolloutState.PAUSED;

/** What became of the changes that were applied to the routers of a site. */
export function Rollout({ devices, act }: { devices: Device[]; act: Act }) {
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
  // One for all routers that were changed together, and best the first of them.
  const undecided = new Map<string, Device>();
  for (const d of devices)
    if (d.rollout) {
      const { first, state } = d.rollout;
      // Each goes back on its own.
      const alone = [RolloutState.UNDOING, RolloutState.STUCK].includes(state);
      const key = `${alone ? d.id : first} ${state}`;
      if (!undecided.has(key) || first === d.id) undecided.set(key, d);
    }
  return (
    <>
      {[...undecided].map(([key, device]) => (
        <Undecided key={key} device={device} devices={devices} act={act} />
      ))}
      {running.some((d) => !waitsForClients(d)) && (
        <Alert
          color="blue"
          icon={<IconGitCompare size={20} />}
          title={
            <News text={`Applying changes: ${done} of ${all.length} done`} />
          }
        >
          <Stack gap="xs">
            <Text size="sm" role="status">
              {explain(sent, queued)}
            </Text>
            <Progress
              aria-label="Applying changes"
              value={Math.round((done / all.length) * 100)}
            />
          </Stack>
        </Alert>
      )}
      {failed.length > 0 && (
        <Alert
          color="red"
          icon={<IconAlertTriangle size={20} />}
          title={<News text={`Apply failed on ${routers(failed.length)}`} />}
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
      {running.length === 0 &&
        undecided.size === 0 &&
        all.length > 0 &&
        done === all.length && (
          <Alert color="green" icon={<IconCheck size={20} />}>
            <News
              text={`${routers(done)} ${done === 1 ? "has" : "have"} the changes.`}
            />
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

/** Something is open about the last change of a router, and those changed with it. */
export function Undecided({
  device,
  devices,
  act,
}: {
  device: Device;
  devices: Device[];
  act: Act;
}) {
  const { busy, error, run } = useAction();
  const { whole } = useContext(Access);
  const { rollout } = device;
  if (!rollout) return null;
  const { state, revision, secondsLeft, problem } = rollout;
  if (state === RolloutState.PLANNED)
    return <Planned device={device} devices={devices} act={act} />;
  const first = devices.find((d) => d.id === rollout.first);
  const name = first ? nameOf(first) : "the first router";
  const decide = (what: "continue" | "keep" | "undo") =>
    run(() => act(() => api.decide(device.id, revision, what)));

  const stuck = state === RolloutState.STUCK;
  const undoing = state === RolloutState.UNDOING;
  const held = waitsForClients(device);
  const left =
    secondsLeft === undefined
      ? ""
      : secondsLeft < 60
        ? "less than a minute"
        : duration(secondsLeft);
  const [color, title = "", text] = {
    [RolloutState.UNSPECIFIED]: ["", "", ""],
    [RolloutState.WAITING]: [
      "blue",
      `Waiting for the devices of ${name}`,
      `${returned(first)} The other routers follow once at least half are.`,
    ],
    [RolloutState.PAUSED]: [
      "orange",
      `Paused, because devices did not come back to ${name}`,
      `${returned(first)} Maybe they need another password, or a network that works. The other routers keep their old config until you continue.`,
    ],
    [RolloutState.TRIAL]: [
      "orange",
      `The last change goes back in ${left}`,
      "Unless someone keeps it, every router that got it returns to its old config. Check that everything works first.",
    ],
    [RolloutState.UNDOING]: [
      "blue",
      `${nameOf(device)} is going back`,
      device.online
        ? "It returns to what it had before the last change."
        : "It is offline, and returns to what it had before the last change once it is back.",
    ],
    [RolloutState.STUCK]: [
      "red",
      `${nameOf(device)} still has the last change`,
      problem,
    ],
    [RolloutState.PLANNED]: ["", "", ""],
  }[state];
  return (
    <Alert
      color={color}
      icon={<IconHistory size={20} />}
      // Not each time that less of it is left.
      title={<News text={title} said={title.replace(` in ${left}`, " soon")} />}
    >
      <Group justify="space-between" gap="sm">
        <Text size="sm" flex="1 1 240px">
          {text}
          {held && left && ` Without a decision, it goes back in ${left}.`}
        </Text>
        {stuck && (
          <Button component="a" href={`#routers/${device.id}/history`}>
            Open history
          </Button>
        )}
        {!stuck && !undoing && (whole || first) && (
          <Group gap="xs" className="edits">
            <Button
              variant="default"
              disabled={busy}
              onClick={() => decide("undo")}
            >
              Go back now
            </Button>
            <Button
              loading={busy}
              onClick={() => decide(held ? "continue" : "keep")}
            >
              {state === RolloutState.PAUSED
                ? "Continue anyway"
                : held
                  ? "Do not wait"
                  : "Keep the change"}
            </Button>
          </Group>
        )}
      </Group>
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </Alert>
  );
}

/** A change that was applied for later. */
function Planned({
  device,
  devices,
  act,
}: {
  device: Device;
  devices: Device[];
  act: Act;
}) {
  const { busy, error, run } = useAction();
  const { whole } = useContext(Access);
  const { rollout } = device;
  if (!rollout) return null;
  const { first, revision, startsAt, inWindow } = rollout;
  // It is 0 for someone who may not know that one.
  const all = devices.filter(
    (d) =>
      d.id === device.id ||
      (first !== 0n &&
        d.rollout?.state === RolloutState.PLANNED &&
        d.rollout.first === first),
  );
  const now = startsAt !== undefined && Number(startsAt) * 1000 <= Date.now();
  const when =
    startsAt === undefined
      ? "without a time, as the server does not know the time zone of the site"
      : now
        ? "to start in a moment"
        : `for ${dateTime(startsAt)}`;
  // Without the first one, the others are cancelled too.
  const cancel = async () => {
    const drops = all.filter((d) => d.id === first);
    for (const { id } of drops.length > 0 ? drops : all) await api.cancel(id);
  };
  return (
    <Alert
      color="blue"
      icon={<IconClock size={20} />}
      title={
        <News text={`Changes for ${routers(all.length)} are planned ${when}`} />
      }
    >
      <Group justify="space-between" gap="sm">
        <Text size="sm" flex="1 1 240px">
          {inWindow
            ? "Each router gets them while the window of its site is open. One that is offline then waits for the next time."
            : "A router that is offline then gets them once it is back."}
          {all.length > 1 && " One goes first."}
        </Text>
        <Group gap="xs" className="edits">
          <Button
            variant="default"
            disabled={busy}
            onClick={() => run(() => act(cancel))}
          >
            Cancel
          </Button>
          {(whole || first !== 0n) && (
            <Button
              loading={busy}
              onClick={() =>
                run(() => act(() => api.decide(device.id, revision, "start")))
              }
            >
              Start now
            </Button>
          )}
        </Group>
      </Group>
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </Alert>
  );
}

/** Who is back on the first router. On another one, they say nothing about it. */
function returned(first?: Device) {
  const clients = first?.returnedClients;
  if (!clients) return "Nobody knows which devices are back.";
  const { before, back, here, cableBefore, cableBack } = clients;
  const elsewhere = back - here;
  let text = `${here} of ${before} devices that were on its Wi-Fi are back`;
  if (elsewhere > 0) text += `, ${elsewhere} on another router`;
  if (cableBefore > 0)
    text += `. On a cable, it is ${cableBack} of ${cableBefore}, but many of those sleep`;
  return `${text}.`;
}
