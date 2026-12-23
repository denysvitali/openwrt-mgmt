import { Badge, Button, Checkbox, Group, Stack, Text } from "@mantine/core";
import { useState } from "react";
import {
  type ImportItem,
  ImportKind,
} from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "../api";
import { Actions, Dialog, ErrorNotice, useAction, useLoad } from "../ui";
import { lanOf } from "./config";
import type { TabProps } from "./Edit";
import { NetworkChoice } from "./Network";

const KINDS = [
  [ImportKind.COUNTRY, "Country"],
  [ImportKind.WIFI, "Wi-Fi"],
  [ImportKind.NETWORK, "Networks"],
  [ImportKind.RESERVATION, "Fixed addresses"],
] as const;

/** Moves what a router already has to its site. */
export function Import(props: TabProps & { onClose: () => void }) {
  const { device, detail, act, onClose } = props;
  const lan = detail.networks[0];
  const { data, error } = useLoad(
    () => api.importable(device.id),
    [lanOf(detail)],
  );
  const [skipped, setSkipped] = useState(new Set<string>());
  const { busy, error: failed, run } = useAction();
  const items = data?.items ?? [];
  const chosen = items.filter((i) => !i.problem && !skipped.has(i.key));
  const close = () => busy || onClose();

  async function submit() {
    const keys = chosen.map((i) => i.key);
    if (await run(() => act(() => api.importToSite(device.id, keys))))
      onClose();
  }

  return (
    <Dialog title={`Import to ${device.site}`} kind="wide" onClose={close}>
      {!data && !error && <Text c="dimmed">Loading…</Text>}
      {data && items.length === 0 && (
        <Text>
          There is nothing to import. The router has no Wi-Fi, networks or fixed
          addresses of its own, or it has not reported them yet. That takes up
          to a minute after it was approved.
        </Text>
      )}
      {items.length > 0 && (
        <Text c="dimmed" size="sm">
          What you choose moves to the settings of the site, and every router
          there gets it. The networks of this router stay as they are. Its own
          Wi-Fi and fixed addresses make way for those of the site in one step.
          Nothing changes until you review and apply it.
        </Text>
      )}
      {lan?.problem && <NetworkChoice {...props} network={lan} />}
      {KINDS.map(([kind, title]) => {
        const group = items.filter((i) => i.kind === kind);
        if (group.length === 0) return null;
        return (
          <Stack key={kind} component="section" gap="sm">
            <Text fw={650}>{title}</Text>
            {group.map((item) => (
              <Item
                key={item.key}
                item={item}
                checked={!item.problem && !skipped.has(item.key)}
                onChange={(on) => {
                  const next = new Set(skipped);
                  if (on) next.delete(item.key);
                  else next.add(item.key);
                  setSkipped(next);
                }}
              />
            ))}
          </Stack>
        );
      })}
      {(error || failed) && <ErrorNotice>{error || failed}</ErrorNotice>}
      <Actions>
        <Button variant="default" disabled={busy} onClick={close}>
          {items.length > 0 ? "Not now" : "Close"}
        </Button>
        {items.length > 0 && (
          <Button
            className="edits"
            loading={busy}
            disabled={chosen.length === 0}
            onClick={submit}
          >
            Import {chosen.length} {chosen.length === 1 ? "item" : "items"}
          </Button>
        )}
      </Actions>
    </Dialog>
  );
}

function Item({
  item,
  checked,
  onChange,
}: {
  item: ImportItem;
  checked: boolean;
  onChange: (on: boolean) => void;
}) {
  return (
    <Checkbox
      checked={checked}
      disabled={item.problem !== ""}
      onChange={(e) => onChange(e.target.checked)}
      label={
        <Group component="span" gap="xs">
          <strong>{item.name}</strong>
          {item.inSite && (
            <Badge color="gray">
              {item.kind === ImportKind.NETWORK
                ? "In the site already"
                : "Replaced by the site's"}
            </Badge>
          )}
        </Group>
      }
      description={item.detail}
      error={item.problem}
    />
  );
}
