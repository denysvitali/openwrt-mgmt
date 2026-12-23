import { Badge, Button, Checkbox, Group, Stack, Text } from "@mantine/core";
import { IconAlertTriangle } from "@tabler/icons-react";
import { useState } from "react";
import {
  ConfigState,
  type Device,
  type DiffLine,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import { Actions, Dialog, ErrorNotice, Key, useAction, useLoad } from "./ui";

const BADGES = {
  [ConfigState.UNSPECIFIED]: undefined,
  [ConfigState.CHANGED]: ["orange", "Changes to apply"],
  [ConfigState.QUEUED]: ["gray", "Waiting to apply"],
  [ConfigState.SENT]: ["blue", "Applying…"],
  [ConfigState.FAILED]: ["red", "Apply failed"],
  [ConfigState.BLOCKED]: ["red", "Cannot configure"],
};

export function ConfigBadge({ device }: { device: Device }) {
  const badge = BADGES[device.config];
  return badge && <Badge color={badge[0]}>{badge[1]}</Badge>;
}

/** Whether there is something for an admin to review. */
export const needsReview = ({ config, localChanges }: Device) =>
  localChanges > 0 ||
  [ConfigState.CHANGED, ConfigState.FAILED, ConfigState.BLOCKED].includes(
    config,
  );

export function Diff({ lines }: { lines: DiffLine[] }) {
  if (lines.length === 0) return <Text c="dimmed">No differences.</Text>;
  return (
    <pre
      className="code diff"
      style={{ background: "var(--soft)", borderRadius: 8 }}
    >
      {lines.map(({ added, text }) => (
        <span key={`${added}${text}`} className={added ? "added" : "removed"}>
          {added ? "+ " : "- "}
          {text}
        </span>
      ))}
    </pre>
  );
}

/** Shows what would change on the routers of a site, and applies it. */
export function Review({
  site,
  only,
  act,
  onClose,
}: {
  site: bigint;
  /** Just this router. */
  only?: bigint;
  act: Act;
  onClose: () => void;
}) {
  const { data, error } = useLoad(() => api.preview(site), []);
  const [skipped, setSkipped] = useState(new Set<bigint>());
  const [overwrite, setOverwrite] = useState(false);
  const { busy, error: failed, run } = useAction();

  const changes = data?.changes.filter((c) => !only || c.deviceId === only);
  const possible = changes?.filter((c) => !c.problem) ?? [];
  const chosen = possible.filter((c) => !skipped.has(c.deviceId));
  const edited = chosen.some((c) => c.localChanges.length > 0);
  const close = () => busy || onClose();

  async function apply() {
    const items = chosen.map(({ deviceId, digest }) => ({
      deviceId,
      digest,
      overwrite,
    }));
    if (await run(() => act(() => api.apply(items)))) onClose();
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
            <ErrorNotice>{change.problem}</ErrorNotice>
          ) : (
            <Diff lines={change.diff} />
          )}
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
        <Text size="sm" c="dimmed">
          {chosen.length > 1 &&
            "One router goes first. The others follow once it works, and stay as they are if it does not. "}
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
