import { Button, Text } from "@mantine/core";
import { useState } from "react";
import {
  type Device,
  RevisionState,
} from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "../App";
import * as api from "../api";
import { Diff } from "../Review";
import {
  Actions,
  Dialog,
  ErrorNotice,
  List,
  Section,
  Status,
  useAction,
  useLoad,
} from "../ui";
import type { TabProps } from "./Edit";

const STATES: Record<RevisionState, [string, string]> = {
  [RevisionState.UNSPECIFIED]: ["gray", "Unknown"],
  [RevisionState.QUEUED]: ["gray", "Waiting"],
  [RevisionState.SENT]: ["blue", "Applying…"],
  [RevisionState.APPLIED]: ["green", "Applied"],
  [RevisionState.FAILED]: ["red", "Failed"],
  [RevisionState.CANCELLED]: ["gray", "Cancelled"],
  [RevisionState.SUPERSEDED]: ["gray", "Replaced"],
};

export function History({ device, detail: { revisions }, act }: TabProps) {
  const [shown, setShown] = useState<bigint>();
  const [all, setAll] = useState(false);
  const current = revisions.find((r) => r.state === RevisionState.APPLIED);
  return (
    <Section
      title="History"
      about={
        revisions.length === 0
          ? "Nothing was applied to this router yet."
          : "What was applied to this router"
      }
    >
      <List
        items={all ? revisions : revisions.slice(0, 10)}
        id={(r) => r.number}
        title="Applied"
        name={(r) =>
          new Date(Number(r.createdAt) * 1000).toLocaleString([], {
            dateStyle: "medium",
            timeStyle: "short",
          })
        }
        columns={[
          {
            title: "Status",
            cell: (r) => {
              const [color, label] = STATES[r.state];
              return (
                <Status color={color}>
                  {r === current ? "On the router" : label}
                </Status>
              );
            },
          },
          { title: "By", cell: (r) => r.author },
          { title: "Note", cell: (r) => r.reason },
        ]}
        actions={(r) =>
          r !== current && (
            <Button
              variant="subtle"
              size="compact-sm"
              aria-label={`Compare revision ${r.number}`}
              onClick={() => setShown(r.number)}
            >
              Compare
            </Button>
          )
        }
      />
      {!all && revisions.length > 10 && (
        <Button variant="subtle" onClick={() => setAll(true)}>
          Show all {revisions.length}
        </Button>
      )}
      {shown !== undefined && (
        <Restore
          device={device}
          number={shown}
          act={act}
          onClose={() => setShown(undefined)}
        />
      )}
    </Section>
  );
}

function Restore({
  device,
  number,
  act,
  onClose,
}: {
  device: Device;
  number: bigint;
  act: Act;
  onClose: () => void;
}) {
  const { data, error } = useLoad(() => api.revision(device.id, number), []);
  const { busy, error: failed, run } = useAction();
  const close = () => busy || onClose();
  return (
    <Dialog title={`Revision ${number}`} kind="wide" onClose={close}>
      <Text>
        What would change on the router if you go back to this revision:
      </Text>
      {data && <Diff lines={data.diff} />}
      {!data && !error && <Text c="dimmed">Loading…</Text>}
      <Text size="sm" c="dimmed">
        The settings stay as they are. Applying them later replaces this
        revision again.
      </Text>
      {(error || failed) && <ErrorNotice>{error || failed}</ErrorNotice>}
      <Actions>
        <Button variant="default" disabled={busy} onClick={close}>
          Cancel
        </Button>
        {data && data.diff.length > 0 && (
          <Button
            className="edits"
            loading={busy}
            onClick={async () => {
              const restore = () => api.restore(device.id, number);
              if (await run(() => act(restore))) onClose();
            }}
          >
            Go back to this
          </Button>
        )}
      </Actions>
    </Dialog>
  );
}
