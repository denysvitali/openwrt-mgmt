import {
  Alert,
  Anchor,
  Badge,
  List as Bullets,
  Button,
  Checkbox,
  Group,
  Menu,
  NativeSelect,
  Stack,
  Text,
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
import * as api from "./api";
import {
  Actions,
  Dialog,
  ErrorNotice,
  Key,
  Status,
  useAction,
  useLoad,
} from "./ui";

const BADGES = {
  [ConfigState.UNSPECIFIED]: undefined,
  [ConfigState.CHANGED]: ["orange", "Changes to apply"],
  [ConfigState.QUEUED]: ["gray", "Waiting to apply"],
  [ConfigState.SENT]: ["blue", "Applying…"],
  [ConfigState.FAILED]: ["red", "Apply failed"],
  [ConfigState.BLOCKED]: ["red", "Cannot configure"],
};

export const configText = ({ config }: Device) => BADGES[config]?.[1];

/** These need a decision, or explain why nothing happens. */
const ROLLOUT_BADGES: Partial<Record<RolloutState, string[]>> = {
  [RolloutState.PAUSED]: ["orange", "Paused"],
  [RolloutState.TRIAL]: ["blue", "Goes back unless kept"],
  [RolloutState.UNDOING]: ["blue", "Going back…"],
  [RolloutState.STUCK]: ["red", "Could not go back"],
};

export function ConfigBadge({ device }: { device: Device }) {
  const { rollout } = device;
  const badge =
    (rollout && ROLLOUT_BADGES[rollout.state]) ?? BADGES[device.config];
  return badge && <Badge color={badge[0]}>{badge[1]}</Badge>;
}

/** Whether there is something for an admin to review. */
export const needsReview = ({ config, localChanges }: Device) =>
  localChanges > 0 ||
  [ConfigState.CHANGED, ConfigState.FAILED, ConfigState.BLOCKED].includes(
    config,
  );

const UNDO = [
  { value: "0", label: "Keep it" },
  { value: "15", label: "Go back after 15 minutes" },
  { value: "60", label: "Go back after 1 hour" },
  { value: "1440", label: "Go back after 24 hours" },
];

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
          Config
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
  const [reviewing, setReviewing] = useState<{ of: string; only?: bigint }>();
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
  const routers = (some = shown) =>
    `${some.length} ${some.length === 1 ? "router" : "routers"}`;
  // Those with changes in several sites, which can be reviewed together.
  const shared = blueprints
    .map((b) => ({ ...b, waiting: shown.filter((d) => follows(d, b.id)) }))
    .filter((b) => new Set(b.waiting.map((d) => d.siteId)).size > 1);
  const whole = here.length > 0 && blueprint && `blueprints/${blueprint}`;
  let text = `Changes wait for ${routers()}`;
  if (own)
    text =
      own.localChanges > 0
        ? "Managed settings were edited on the router"
        : "There are changes to apply";
  else if (first && others.length === 0 && here.length === 0)
    text += ` in ${first[1]}`;
  return (
    <>
      {first && (
        <div className="change-bar edits" role="status">
          <Status color="orange">{text}</Status>
          {whole || others.length === 0 ? (
            <Button
              onClick={() =>
                setReviewing({
                  of: whole || `sites/${first[0]}`,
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
                    onClick={() => setReviewing({ of: `blueprints/${id}` })}
                  >
                    {name}: {routers(waiting)}
                  </Menu.Item>
                ))}
                {shared.length > 0 && <Menu.Label>Sites</Menu.Label>}
                {[...sites].map(([id, name]) => (
                  <Menu.Item
                    key={id}
                    onClick={() => setReviewing({ of: `sites/${id}` })}
                  >
                    {name}: {routers(shown.filter((d) => d.siteId === id))}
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
          act={act}
          onClose={() => setReviewing(undefined)}
        />
      )}
    </>
  );
}

/** Shows what would change on some routers, and applies it. */
function Review({
  of,
  only,
  act,
  onClose,
}: {
  /** What `api.preview` takes. */
  of: string;
  /** Just this router. */
  only?: bigint;
  act: Act;
  onClose: () => void;
}) {
  const { data, error, reload } = useLoad(() => api.preview(of), []);
  const [skipped, setSkipped] = useState(new Set<bigint>());
  const [overwrite, setOverwrite] = useState(false);
  const [undo, setUndo] = useState("0");
  const { busy, error: failed, run } = useAction();

  const changes = data?.changes.filter((c) => !only || c.deviceId === only);
  const possible = changes?.filter((c) => !c.problem) ?? [];
  const sites = new Set(changes?.map((c) => c.site));
  const chosen = possible.filter((c) => !skipped.has(c.deviceId));
  const lost = undo === "0" ? [] : chosen.filter((c) => c.lost.length > 0);
  const edited = chosen.some((c) => c.localChanges.length > 0);
  const close = () => busy || onClose();

  async function apply() {
    const items = chosen.map(({ deviceId, digest }) => ({
      deviceId,
      digest,
      overwrite,
    }));
    if (await run(() => act(() => api.apply(items, Number(undo))))) onClose();
  }

  return (
    <Dialog title="Review changes" kind="wide" onClose={close}>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {!changes && !error && <Text c="dimmed">Loading…</Text>}
      {changes?.length === 0 && (
        <Text>Every router has what the settings ask for.</Text>
      )}
      {changes?.map((change) => (
        <Stack key={change.deviceId} component="section" gap="xs">
          <Checkbox
            disabled={change.problem !== ""}
            checked={!change.problem && !skipped.has(change.deviceId)}
            onChange={(e) => {
              const next = new Set(skipped);
              if (e.target.checked) next.delete(change.deviceId);
              else next.add(change.deviceId);
              setSkipped(next);
            }}
            label={
              <Group component="span" gap="xs">
                <strong>{change.name || "Unnamed router"}</strong>
                {sites.size > 1 && (
                  <Text span size="sm">
                    in {change.site}
                  </Text>
                )}
                <Key value={change.fingerprint} />
                {!change.online && (
                  <Text span size="sm" c="dimmed">
                    offline, gets it once it is back
                  </Text>
                )}
              </Group>
            }
          />
          {change.problem ? (
            <ErrorNotice>
              {change.problem}{" "}
              <Anchor
                href={`#routers/${change.deviceId}/network`}
                onClick={onClose}
              >
                Open its networks
              </Anchor>
            </ErrorNotice>
          ) : (
            <Changes summary={change.summary} diff={change.diff} />
          )}
          <Warnings change={change} act={act} onChanged={reload} />
          {change.localChanges.length > 0 && (
            <Group gap="xs" wrap="nowrap" c="orange">
              <IconAlertTriangle size={18} style={{ flexShrink: 0 }} />
              <Text size="sm">
                Edited on the router: {change.localChanges.join(", ")}
              </Text>
            </Group>
          )}
        </Stack>
      ))}
      {edited && (
        <Checkbox
          checked={overwrite}
          onChange={(e) => setOverwrite(e.target.checked)}
          label="Overwrite what was edited on the routers"
        />
      )}
      {possible.length > 0 && (
        <NativeSelect
          label="If nobody presses Keep"
          description="Going back helps if you could lock yourself out. The time starts once the change works on the first router."
          value={undo}
          onChange={(e) => setUndo(e.target.value)}
          data={UNDO}
        />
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
            disabled={chosen.length === 0}
            onClick={apply}
            className="edits"
          >
            Apply to {chosen.length}{" "}
            {chosen.length === 1 ? "router" : "routers"}
          </Button>
        )}
      </Actions>
    </Dialog>
  );
}
