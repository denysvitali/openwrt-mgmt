import { Button, Checkbox, Text } from "@mantine/core";
import { useState } from "react";
import {
  type Device,
  type Revision,
  RevisionState,
} from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "../App";
import * as api from "../api";
import { Events } from "../Events";
import { dateTime } from "../format";
import { Changes, Notes } from "../Review";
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
  [RevisionState.PLANNED]: ["gray", "Planned"],
  [RevisionState.QUEUED]: ["gray", "Waiting"],
  [RevisionState.SENT]: ["blue", "Applying…"],
  // The one in use is green.
  [RevisionState.APPLIED]: ["gray", "Applied"],
  [RevisionState.FAILED]: ["red", "Failed"],
  [RevisionState.CANCELLED]: ["gray", "Cancelled"],
  [RevisionState.SUPERSEDED]: ["gray", "Replaced"],
};

/** What the router had before the server changed anything. */
const FIRST = 0n;

export function History({
  device,
  detail: { revisions },
  act,
  loadedAt,
}: TabProps & { loadedAt?: Date }) {
  const [shown, setShown] = useState<bigint>();
  const [all, setAll] = useState(false);
  const current = revisions.find((r) => r.state === RevisionState.APPLIED);
  const steps: { number: bigint; revision?: Revision }[] = revisions.map(
    (revision) => ({ number: revision.number, revision }),
  );
  // Old revisions go away, and with them what was there before.
  if (current && revisions.some((r) => r.number === 1n))
    steps.push({ number: FIRST });
  return (
    <>
      <Section
        title="Changes"
        about={
          revisions.length === 0
            ? "Nothing was applied to this router yet."
            : "What was applied to this router. You can go back to any of it."
        }
      >
        <List
          items={all ? steps : steps.slice(0, 10)}
          id={(s) => s.number}
          title="Applied"
          name={({ revision }) =>
            revision ? dateTime(revision.createdAt) : "Before the first change"
          }
          columns={[
            {
              title: "Status",
              cell: ({ revision }) => {
                if (!revision) return "";
                const [color, label] = STATES[revision.state];
                return (
                  <Status color={revision === current ? "green" : color}>
                    {revision === current ? "On the router" : label}
                  </Status>
                );
              },
            },
            // What the events call it.
            {
              title: "Revision",
              cell: ({ revision }) => revision && String(revision.number),
            },
            { title: "By", cell: ({ revision }) => revision?.author },
            { title: "Note", cell: ({ revision }) => revision?.reason },
          ]}
          actions={({ number, revision }) =>
            revision !== current && (
              <Button
                variant="subtle"
                size="compact-sm"
                aria-label={
                  revision
                    ? `Compare revision ${number}`
                    : "Compare with before the first change"
                }
                onClick={() => setShown(number)}
              >
                Compare
              </Button>
            )
          }
        />
        {!all && steps.length > 10 && (
          <Button variant="subtle" onClick={() => setAll(true)}>
            Show all {steps.length}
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
      <Events of={`devices/${device.id}`} loadedAt={loadedAt} />
    </>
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
  const [overwrite, setOverwrite] = useState(false);
  const { busy, error: failed, run } = useAction();
  const close = () => busy || onClose();
  const first = number === FIRST;
  return (
    <Dialog
      title={first ? "Before the first change" : `Revision ${number}`}
      kind="wide"
      onClose={close}
    >
      <Text>
        {first
          ? "What would change on the router if you go back to what it had before:"
          : "What would change on the router if you go back to this revision:"}
      </Text>
      {data && <Changes summary={data.summary} diff={data.diff} />}
      {data && <Notes lines={data.warnings} />}
      {!data && !error && <Text c="dimmed">Loading…</Text>}
      {device.localChanges > 0 && (
        <Checkbox
          className="edits"
          checked={overwrite}
          onChange={(e) => setOverwrite(e.target.checked)}
          label="Overwrite what was edited on the router"
        />
      )}
      <Text size="sm" c="dimmed">
        The settings stay as they are. Applying them later replaces this again.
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
              const restore = () => api.restore(device.id, number, overwrite);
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
