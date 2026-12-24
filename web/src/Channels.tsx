import { create } from "@bufbuild/protobuf";
import { Button, Checkbox, Loader, Text } from "@mantine/core";
import { IconWifi } from "@tabler/icons-react";
import { useContext, useEffect, useState } from "react";
import type {
  Device,
  RadioPlan,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import { Band, RadioSchema } from "../gen/openwrt_mgmt/settings/v1/settings_pb";
import type { Act } from "./App";
import * as api from "./api";
import { dateTime } from "./format";
import { save } from "./router/Edit";
import {
  Actions,
  CanEdit,
  Dialog,
  ErrorNotice,
  List,
  nameOf,
  Section,
  Status,
  useAction,
  useLoad,
} from "./ui";

export const BANDS = [
  [Band.BAND_2G, "2.4 GHz"],
  [Band.BAND_5G, "5 GHz"],
  [Band.BAND_6G, "6 GHz"],
] as const;

const key = (radio: RadioPlan) => `${radio.deviceId} ${radio.radio}`;
const isBetter = (radio: RadioPlan) =>
  !radio.problem && radio.bestChannel !== radio.channel;
const share = (others: number) =>
  others === 0
    ? "alone"
    : `with ${others} ${others === 1 ? "other" : "others"}`;

/** Finds channels for all routers of a site together. */
export function Channels(props: { site: bigint; devices: Device[]; act: Act }) {
  const [open, setOpen] = useState(false);
  return (
    <Section
      title="Channels"
      about="Find those where the routers of this site are least in the way of each other and of the neighbors."
      action={
        <Button variant="default" onClick={() => setOpen(true)}>
          Plan channels
        </Button>
      }
    >
      {open && <Plan {...props} onClose={() => setOpen(false)} />}
    </Section>
  );
}

function Plan({
  site,
  devices,
  act,
  onClose,
}: {
  site: bigint;
  devices: Device[];
  act: Act;
  onClose: () => void;
}) {
  const { data, error, reload } = useLoad(() => api.channelPlan(site), [site]);
  const [skipped, setSkipped] = useState<ReadonlySet<string>>(new Set());
  const { busy, error: failed, run } = useAction();
  const canEdit = useContext(CanEdit);
  const running = !!data?.scanning;

  // biome-ignore lint/correctness/useExhaustiveDependencies: again after each answer
  useEffect(() => {
    if (!running) return;
    const timer = setInterval(reload, 3000);
    return () => clearInterval(timer);
  }, [running]);

  const name = (id: bigint) => {
    const device = devices.find((d) => d.id === id);
    return device ? nameOf(device) : "A router";
  };
  const label = (radio: RadioPlan) =>
    `${name(radio.deviceId)}, ${BANDS.find(([b]) => b === radio.band)?.[1]}`;
  const radios = data?.radios ?? [];
  const better = radios.filter(isBetter);
  const chosen = better.filter((r) => !skipped.has(key(r)));
  const close = () => busy || onClose();

  async function submit() {
    const routers = new Set(chosen.map((r) => r.deviceId));
    const saveAll = async () => {
      for (const id of routers) {
        const wanted = chosen.filter((r) => r.deviceId === id);
        await save(id, (settings) => {
          const radios = [...settings.radios];
          for (const { radio: name, bestChannel } of wanted) {
            const channel = String(bestChannel);
            const at = radios.findIndex((r) => r.name === name);
            const old = radios[at] ?? create(RadioSchema, { name });
            radios.splice(at < 0 ? radios.length : at, 1, { ...old, channel });
          }
          return { ...settings, radios };
        });
      }
    };
    if (await run(() => act(saveAll))) onClose();
    // Some may be saved.
    else reload();
  }

  return (
    <Dialog title="Plan channels" kind="wide" onClose={close}>
      <Text c="dimmed" size="sm">
        One router after the other looks for other networks. That interrupts its
        Wi-Fi again and again for up to 40 seconds, also for you if you use it.
        Then you see which channels fit better. Nothing changes until you save
        them, review and apply.
      </Text>
      {!data && !error && <Text c="dimmed">Loading…</Text>}
      {running && (
        <Text role="status">
          <Loader size="xs" mr="xs" />
          {name(data.scanning)} is listening
          {data.waiting > 0 && `, ${data.waiting} more to go`}. You can close
          this and come back later.
        </Text>
      )}
      {!!data?.finishedAt && (
        <>
          <Text>
            {better.length > 0
              ? "Some radios have a better channel."
              : radios.some((r) => !r.problem)
                ? "The channels are fine as they are."
                : "There is nothing to propose."}{" "}
            <Text span c="dimmed" size="sm">
              Found {dateTime(data.finishedAt)}
            </Text>
          </Text>
          <List
            items={radios}
            id={key}
            title="Radio"
            name={label}
            icon={() => <IconWifi size={18} />}
            columns={[
              {
                title: "Now",
                cell: (r) => `${r.channel} ${share(r.others)}`,
              },
              {
                title: "Better",
                cell: (r) =>
                  isBetter(r) ? (
                    <Status color="green">
                      {`${r.bestChannel}${r.radar ? " (radar)" : ""} ${share(r.bestOthers)}`}
                    </Status>
                  ) : (
                    <Text span inherit c="dimmed">
                      {r.problem || "Stays"}
                    </Text>
                  ),
              },
            ]}
            actions={
              canEdit && better.length > 0
                ? (r) =>
                    isBetter(r) && (
                      <Checkbox
                        aria-label={`Use channel ${r.bestChannel} on ${label(r)}`}
                        checked={!skipped.has(key(r))}
                        onChange={(event) => {
                          const next = new Set(skipped);
                          if (event.target.checked) next.delete(key(r));
                          else next.add(key(r));
                          setSkipped(next);
                        }}
                      />
                    )
                : undefined
            }
          />
          {better.some((r) => r.radar) && (
            <Text c="dimmed" size="sm">
              With radar, the Wi-Fi starts one to ten minutes later, and has to
              leave the channel if it hears some.
            </Text>
          )}
        </>
      )}
      {(failed || error) && <ErrorNotice>{failed || error}</ErrorNotice>}
      <Actions>
        <Button variant="default" disabled={busy} onClick={close}>
          Close
        </Button>
        {data && !running && (
          <Button
            className="edits"
            variant={better.length > 0 ? "default" : "filled"}
            disabled={busy}
            onClick={async () => {
              await run(() => api.planChannels(site));
              reload();
            }}
          >
            {data.finishedAt ? "Look again" : "Look for networks"}
          </Button>
        )}
        {better.length > 0 && (
          <Button
            className="edits"
            loading={busy}
            disabled={chosen.length === 0}
            onClick={submit}
          >
            Save {chosen.length} {chosen.length === 1 ? "channel" : "channels"}
          </Button>
        )}
      </Actions>
    </Dialog>
  );
}
