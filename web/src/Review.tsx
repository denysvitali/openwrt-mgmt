import {
  Alert,
  Anchor,
  Badge,
  List as Bullets,
  Button,
  Card,
  Checkbox,
  Group,
  Input,
  Menu,
  SegmentedControl,
  Stack,
  Text,
  TextInput,
} from "@mantine/core";
import {
  IconAlertTriangle,
  IconChevronDown,
  IconChevronRight,
} from "@tabler/icons-react";
import { type ReactNode, useState } from "react";
import {
  AgentUpdate,
  type Blueprint,
  ConfigState,
  type Device,
  type DiffLine,
  type PlannedChange,
  RolloutState,
  type Site,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import { announce } from "./announce";
import * as api from "./api";
import {
  Actions,
  Dialog,
  ErrorNotice,
  Key,
  nameOf,
  Status,
  useAction,
  useLoad,
} from "./ui";
import { opens } from "./Window";

const BADGES = {
  [ConfigState.UNSPECIFIED]: undefined,
  [ConfigState.CHANGED]: ["orange", "Changes to apply"],
  [ConfigState.PLANNED]: ["gray", "Planned"],
  [ConfigState.QUEUED]: ["gray", "Waiting to apply"],
  [ConfigState.SENT]: ["blue", "Applying…"],
  [ConfigState.FAILED]: ["red", "Apply failed"],
  [ConfigState.BLOCKED]: ["red", "Cannot configure"],
  [ConfigState.ONLY_MONITORED]: ["gray", "Monitoring only"],
};

export const configText = ({ config }: Device) => BADGES[config]?.[1];

/** These need a decision, or explain why nothing happens. */
const ROLLOUT_BADGES: Partial<Record<RolloutState, string[]>> = {
  [RolloutState.PAUSED]: ["orange", "Paused"],
  [RolloutState.TRIAL]: ["orange", "Goes back unless kept"],
  [RolloutState.UNDOING]: ["blue", "Going back…"],
  [RolloutState.STUCK]: ["red", "Could not go back"],
};

export function ConfigBadge({ device }: { device: Device }) {
  const { rollout } = device;
  const badge =
    (rollout && ROLLOUT_BADGES[rollout.state]) ?? BADGES[device.config];
  return badge && <Badge color={badge[0]}>{badge[1]}</Badge>;
}

export const isOnlyMonitored = ({ config }: Device) =>
  config === ConfigState.ONLY_MONITORED;

/** Whether there is something for an admin to review. */
export const needsReview = ({ config, localChanges }: Device) =>
  // Nobody could apply anything there.
  (localChanges > 0 && config !== ConfigState.ONLY_MONITORED) ||
  [ConfigState.CHANGED, ConfigState.FAILED, ConfigState.BLOCKED].includes(
    config,
  );

/** For who expects the settings of a site on all of its routers. */
export const onlyMonitored = (names: string[]) =>
  names.length > 3
    ? `${names.length} routers only allow monitoring, so they do not get this.`
    : `${names.join(", ")} only ${names.length === 1 ? "allows monitoring, so it does" : "allow monitoring, so they do"} not get this.`;

const UNDO = [
  { value: "0", label: "Never" },
  { value: "15", label: "15 minutes" },
  { value: "60", label: "1 hour" },
  { value: "1440", label: "24 hours" },
];
type Start = "now" | "window" | "time";

/** What a config means for a router, in words. The config itself on demand. */
export function Changes({
  summary,
  diff,
}: {
  summary: string[];
  diff: DiffLine[];
}) {
  const [opened, setOpened] = useState(false);
  if (summary.length === 0 && diff.length === 0)
    return <Text c="dimmed">No differences.</Text>;
  const lines = (
    <pre
      className="code diff"
      style={{ background: "var(--soft)", borderRadius: 8 }}
    >
      {diff.map(({ added, text }) => (
        <span key={`${added}${text}`} className={added ? "added" : "removed"}>
          {added ? "+ " : "- "}
          {text}
        </span>
      ))}
    </pre>
  );
  if (summary.length === 0) return lines;
  return (
    <>
      <Bullets size="sm" spacing={4}>
        {summary.map((line) => (
          <Bullets.Item key={line}>{line}</Bullets.Item>
        ))}
      </Bullets>
      {/* LuCI may only need a certificate, which is not in the config. */}
      {diff.length > 0 && (
        <Button
          variant="subtle"
          size="compact-sm"
          style={{ alignSelf: "flex-start" }}
          leftSection={
            opened ? (
              <IconChevronDown size={16} />
            ) : (
              <IconChevronRight size={16} />
            )
          }
          aria-expanded={opened}
          onClick={() => setOpened(!opened)}
        >
          {opened ? "Hide config" : "Show config"}
        </Button>
      )}
      {opened && lines}
    </>
  );
}

/** What an admin should know before applying it. */
export function Notes({
  lines,
  children,
}: {
  lines: string[];
  children?: ReactNode;
}) {
  if (lines.length === 0) return null;
  return (
    <Alert color="orange" icon={<IconAlertTriangle size={20} />}>
      <Stack gap="xs" align="flex-start">
        {lines.map((line) => (
          <Text key={line} size="sm">
            {line}
          </Text>
        ))}
        {children}
      </Stack>
    </Alert>
  );
}

function Warnings({
  change: { deviceId, warnings, duplicates },
  act,
  onChanged,
}: {
  change: PlannedChange;
  act: Act;
  onChanged: () => void;
}) {
  const { busy, error, run } = useAction();
  const turnOff = () => api.importToSite(deviceId, duplicates);
  return (
    <Notes lines={warnings}>
      {duplicates.length > 0 && (
        <Button
          className="edits"
          variant="default"
          size="xs"
          loading={busy}
          onClick={async () => {
            if (await run(() => act(turnOff))) onChanged();
          }}
        >
          Turn off the router's own
        </Button>
      )}
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </Notes>
  );
}

const routers = (count: number) =>
  `${count} ${count === 1 ? "router" : "routers"}`;

/**
 * Stays in view on every page while changes wait. On the page of a router, a
 * site or a blueprint, its own come first.
 */
export function Waiting({
  devices,
  sites: allSites,
  blueprints,
  router,
  site,
  blueprint,
  act,
}: {
  devices: Device[];
  sites: Site[];
  blueprints: Blueprint[];
  /** The one on this page. */
  router?: bigint;
  site?: bigint;
  blueprint?: bigint;
  act: Act;
}) {
  const [reviewing, setReviewing] = useState<{
    of: string;
    name: string;
    only?: bigint;
  }>();
  const waiting = devices.filter(
    (d) =>
      d.approved &&
      needsReview(d) &&
      // First, these need something else than a review.
      d.config !== ConfigState.BLOCKED &&
      d.agentUpdate !== AgentUpdate.MANUAL,
  );
  const own = waiting.find((d) => d.id === router);
  const follows = (d: Device, blueprint?: bigint) =>
    allSites.some((s) => s.id === d.siteId && s.blueprintId === blueprint);
  const here = waiting.filter((d) =>
    blueprint ? follows(d, blueprint) : d.siteId === site,
  );
  const shown = own ? [own] : here.length > 0 ? here : waiting;
  const sites = new Map(shown.map((d) => [d.siteId, d.site]));
  const [first, ...others] = sites;
  // Those with changes in several sites, which can be reviewed together.
  const shared = blueprints
    .map((b) => ({ ...b, waiting: shown.filter((d) => follows(d, b.id)) }))
    .filter((b) => new Set(b.waiting.map((d) => d.siteId)).size > 1);
  const whole = here.length > 0 && blueprint && `blueprints/${blueprint}`;
  const blueprintName = blueprints.find((b) => b.id === blueprint)?.name ?? "";
  const edited = own && own.localChanges > 0;
  const where = own
    ? nameOf(own)
    : whole
      ? blueprintName
      : others.length > 0
        ? `${sites.size} sites`
        : first?.[1];
  return (
    <>
      {first && (
        <div className="change-bar edits" role="status">
          <div>
            <Status color="orange">
              <Text span size="sm" fw={600}>
                {edited
                  ? "Managed settings were edited on the router"
                  : own
                    ? "Changes to apply"
                    : `Changes for ${routers(shown.length)}`}
              </Text>
            </Status>
            <Text size="xs" c="dimmed" lineClamp={1}>
              {where}
              {!own &&
                others.length === 0 &&
                shown.length <= 3 &&
                `: ${shown.map(nameOf).join(", ")}`}
            </Text>
          </div>
          {whole || others.length === 0 ? (
            <Button
              onClick={() =>
                setReviewing({
                  of: whole || `sites/${first[0]}`,
                  name: own ? nameOf(own) : whole ? blueprintName : first[1],
                  only: own?.id,
                })
              }
            >
              Review changes
            </Button>
          ) : (
            <Menu position="top-end" shadow="md">
              <Menu.Target>
                <Button rightSection={<IconChevronDown size={16} />}>
                  Review changes
                </Button>
              </Menu.Target>
              <Menu.Dropdown>
                {shared.length > 0 && <Menu.Label>Blueprints</Menu.Label>}
                {shared.map(({ id, name, waiting }) => (
                  <Menu.Item
                    key={id}
                    onClick={() =>
                      setReviewing({ of: `blueprints/${id}`, name })
                    }
                  >
                    {name}: {routers(waiting.length)}
                  </Menu.Item>
                ))}
                {shared.length > 0 && <Menu.Label>Sites</Menu.Label>}
                {[...sites].map(([id, name]) => (
                  <Menu.Item
                    key={id}
                    onClick={() => setReviewing({ of: `sites/${id}`, name })}
                  >
                    {name}:{" "}
                    {routers(shown.filter((d) => d.siteId === id).length)}
                  </Menu.Item>
                ))}
              </Menu.Dropdown>
            </Menu>
          )}
        </div>
      )}
      {reviewing && (
        <Review
          {...reviewing}
          allSites={allSites}
          act={act}
          onClose={() => setReviewing(undefined)}
        />
      )}
    </>
  );
}

/** Shows what would change on some routers, and applies it. */
export function Review({
  of,
  name,
  only,
  allSites,
  act,
  onClose,
}: {
  /** What `api.preview` takes. */
  of: string;
  /** Of the site or blueprint, or of the router if there is only one. */
  name: string;
  /** Just this router. */
  only?: bigint;
  allSites: Site[];
  act: Act;
  onClose: () => void;
}) {
  const { data, error, reload } = useLoad(() => api.preview(of), []);
  const [skipped, setSkipped] = useState(new Set<bigint>());
  const [overwritten, setOverwritten] = useState(new Set<bigint>());
  const [undo, setUndo] = useState("0");
  const [wanted, setStart] = useState<Start>("now");
  const [at, setAt] = useState("");
  const { busy, error: failed, run } = useAction();

  const all = data?.changes.filter((c) => !only || c.deviceId === only);
  const changes = all?.filter((c) => !c.onlyMonitored);
  const monitored = all?.filter((c) => c.onlyMonitored) ?? [];
  const possible = changes?.filter((c) => !c.problem) ?? [];
  const sites = new Set(changes?.map((c) => c.site));
  const blocked = (changes?.length ?? 0) - possible.length;
  const chosen = possible.filter((c) => !skipped.has(c.deviceId));
  const edited = chosen.filter((c) => c.localChanges.length > 0).length;
  const time = UNDO.find((u) => u.value === undo && undo !== "0")?.label;
  const lost = time ? chosen.filter((c) => c.lost.length > 0) : [];
  const close = () => busy || onClose();
  const windows = [...new Set(chosen.map((c) => c.site))].map((name) =>
    allSites.find((s) => s.name === name),
  );
  const hasWindow =
    windows.length > 0 && windows.every((s) => s?.windowOpens !== undefined);
  const start = wanted === "window" && !hasWindow ? "now" : wanted;
  // Nobody could look at it so soon.
  const undos = UNDO.filter((u) => start === "now" || u.value !== "15");
  function choose(start: Start) {
    setStart(start);
    if (start !== "now" && undo === "15") setUndo("60");
  }

  async function apply() {
    const items = chosen.map(({ deviceId, digest }) => ({
      deviceId,
      digest,
      overwrite: overwritten.has(deviceId),
    }));
    const when = {
      now: {},
      window: { inWindow: true },
      time: { startsAt: BigInt(Math.floor(Date.parse(at) / 1000) || 0) },
    }[start];
    if (await run(() => act(() => api.apply(items, Number(undo), when)))) {
      announce(
        `${start === "now" ? "Applying to" : "Planned for"} ${routers(items.length)}`,
      );
      onClose();
    }
  }

  return (
    <Dialog title={`Review changes: ${name}`} kind="wide" onClose={close}>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {!changes && !error && <Text c="dimmed">Loading…</Text>}
      {changes?.length === 0 && (
        <Text>
          Every {monitored.length > 0 && "other "}router has what the settings
          ask for.
        </Text>
      )}
      {changes && changes.length > 1 && (
        <Group gap="4px 16px">
          <Text size="sm" fw={600} role="status">
            {chosen.length} of {routers(changes.length)} chosen
          </Text>
          {blocked > 0 && (
            <Status color="red">{blocked} cannot be configured</Status>
          )}
          {edited > 0 && (
            <Status color="orange">{edited} edited on the router</Status>
          )}
        </Group>
      )}
      {changes?.map((change) => (
        <RouterChange
          key={change.deviceId}
          change={change}
          showSite={sites.size > 1}
          chosen={!skipped.has(change.deviceId)}
          onChoose={(on) => setSkipped(toggled(skipped, change.deviceId, !on))}
          overwrite={overwritten.has(change.deviceId)}
          onOverwrite={(on) =>
            setOverwritten(toggled(overwritten, change.deviceId, on))
          }
          act={act}
          onChanged={reload}
          onLeave={onClose}
        />
      ))}
      {monitored.length > 0 && (
        <Text size="sm" c="dimmed">
          {onlyMonitored(monitored.map((c) => c.name || "Unnamed router"))}
        </Text>
      )}
      {possible.length > 0 && (
        <Input.Wrapper label="Start" labelElement="div">
          <SegmentedControl
            fullWidth
            mt={4}
            aria-label="Start"
            value={start}
            onChange={(value) => choose(value as Start)}
            data={[
              { value: "now", label: "Now" },
              ...(hasWindow
                ? [{ value: "window", label: "In the window" }]
                : []),
              { value: "time", label: "At a time" },
            ]}
          />
          {start === "time" && (
            <TextInput
              type="datetime-local"
              mt="xs"
              label="Day and time, where you are"
              value={at}
              onChange={(e) => setAt(e.target.value)}
            />
          )}
          {start !== "now" && (
            <Text size="sm" mt="xs" role="status">
              {start === "window" &&
                `Each router gets the changes while the window of its site is open. ${windows.length === 1 ? `Next: ${opens(windows[0]?.windowOpens)}. ` : ""}`}
              Nobody may be watching then. Consider letting them go back unless
              someone keeps them, and set up notifications.
            </Text>
          )}
        </Input.Wrapper>
      )}
      {possible.length > 0 && (
        <Input.Wrapper
          label="Go back unless someone presses Keep"
          labelElement="div"
        >
          <SegmentedControl
            fullWidth
            mt={4}
            aria-label="Go back unless someone presses Keep"
            value={undo}
            onChange={setUndo}
            data={undos}
          />
          <Text size="sm" mt="xs" role="status">
            {time
              ? `Every router that got the changes goes back to its old config after ${time}, unless someone presses Keep here. The time starts once they work on the first router.`
              : "The changes stay. Choose a time if they could lock you or others out."}
          </Text>
        </Input.Wrapper>
      )}
      <Notes
        lines={lost.flatMap((c) =>
          c.lost.map((text) => `If ${c.name} goes back: ${text}`),
        )}
      />
      {possible.length > 0 && (
        <Text size="sm" c="dimmed">
          {chosen.length > 1 &&
            "One router goes first. The others follow once it works and the devices on its Wi-Fi are back, and stay as they are if it does not. "}
          A router that loses contact goes back to its old config by itself.
          Wi-Fi and networks can be interrupted for a moment.
        </Text>
      )}
      {failed && <ErrorNotice>{failed}</ErrorNotice>}
      <Actions>
        <Button variant="default" disabled={busy} onClick={close}>
          {possible.length > 0 ? "Cancel" : "Close"}
        </Button>
        {possible.length > 0 && (
          <Button
            loading={busy}
            disabled={chosen.length === 0 || (start === "time" && !at)}
            onClick={apply}
            className="edits"
          >
            {start === "now" ? "Apply to" : "Plan for"} {routers(chosen.length)}
          </Button>
        )}
      </Actions>
    </Dialog>
  );
}

function toggled(set: Set<bigint>, id: bigint, on: boolean) {
  const next = new Set(set);
  if (on) next.add(id);
  else next.delete(id);
  return next;
}

/** What one router gets, and what has to be decided about it. */
function RouterChange({
  change,
  showSite,
  chosen,
  onChoose,
  overwrite,
  onOverwrite,
  act,
  onChanged,
  onLeave,
}: {
  change: PlannedChange;
  /** The routers are from several sites. */
  showSite: boolean;
  chosen: boolean;
  onChoose: (on: boolean) => void;
  /** Replace what was edited on the router. */
  overwrite: boolean;
  onOverwrite: (on: boolean) => void;
  act: Act;
  onChanged: () => void;
  /** Closes the review to show something else. */
  onLeave: () => void;
}) {
  const { deviceId, problem, localChanges } = change;
  const who = (
    <Group component="span" gap="4px 8px">
      <Text span size="sm" fw={600}>
        {change.name || "Unnamed router"}
      </Text>
      {showSite && (
        <Text span size="sm">
          in {change.site}
        </Text>
      )}
      <Key value={change.fingerprint} />
      {!change.online && (
        <Status color="red">
          {problem ? "Offline" : "Offline, gets it once it is back"}
        </Status>
      )}
    </Group>
  );
  return (
    <Card component="section">
      <Stack gap="sm">
        {problem ? (
          who
        ) : (
          <Checkbox
            checked={chosen}
            onChange={(e) => onChoose(e.target.checked)}
            label={who}
          />
        )}
        {problem ? (
          <ErrorNotice>
            {problem}{" "}
            <Anchor
              size="sm"
              href={`#routers/${deviceId}/network`}
              onClick={onLeave}
            >
              Open its networks
            </Anchor>
          </ErrorNotice>
        ) : !chosen ? (
          <Text size="sm" c="dimmed">
            Keeps its config for now.
          </Text>
        ) : (
          <Changes summary={change.summary} diff={change.diff} />
        )}
        {(problem || chosen) && (
          <Warnings change={change} act={act} onChanged={onChanged} />
        )}
        {!problem && chosen && localChanges.length > 0 && (
          <Alert
            color="orange"
            icon={<IconAlertTriangle size={20} />}
            title="Edited on the router"
          >
            <Stack gap="xs">
              <Text size="sm">{localChanges.join(", ")}</Text>
              <Checkbox
                checked={overwrite}
                onChange={(e) => onOverwrite(e.target.checked)}
                label="Overwrite these edits"
                description="Without this, the router may refuse the changes."
              />
            </Stack>
          </Alert>
        )}
      </Stack>
    </Card>
  );
}
