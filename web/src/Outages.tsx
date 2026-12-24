import { Anchor, Text } from "@mantine/core";
import {
  type Device,
  type Outage,
  OutageCause,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import { availability, duration } from "./format";
import {
  type Column,
  ErrorNotice,
  Facts,
  List,
  nameOf,
  Section,
  Status,
  useLoad,
} from "./ui";

const DAYS = 30;
const CAUSES: Record<OutageCause, string> = {
  [OutageCause.UNSPECIFIED]: "Unknown",
  [OutageCause.POWER]: "No power, or it restarted",
  [OutageCause.LINE]: "No internet, the router kept running",
  [OutageCause.SERVER]: "This server was not running",
};

/** When routers were away in the last weeks. */
export function Outages({
  of,
  devices,
  loadedAt,
}: {
  /** What `api.outages` takes. */
  of: string;
  /** Those it can be about. */
  devices: Device[];
  loadedAt?: Date;
}) {
  // The server looks for them once a minute.
  const minute = Math.floor((loadedAt?.getTime() ?? 0) / 60_000);
  const { data, error } = useLoad(
    () => api.outages(of, DAYS * 24),
    [of, minute],
  );
  const single = devices.length === 1;
  const name = (id: bigint) => {
    const device = devices.find((d) => d.id === id);
    return device ? nameOf(device) : "Removed router";
  };
  const shares = data?.availability.filter((a) => a.share < 1) ?? [];
  const router: Column<Outage> = {
    title: "Router",
    cell: (o) => (
      <Anchor href={`#routers/${o.deviceId}`} size="sm">
        {name(o.deviceId)}
      </Anchor>
    ),
  };
  return (
    <Section
      title="Outages"
      about={`Longer than three minutes, in the last ${DAYS} days`}
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {data?.outages.length === 0 && <Text c="dimmed">There were none.</Text>}
      <Facts
        facts={shares.map(({ deviceId, share }) => [
          single ? "Online" : `${name(deviceId)} online`,
          availability(share),
        ])}
      />
      <List
        items={data?.outages ?? []}
        id={(o) => `${o.deviceId} ${o.startedAt}`}
        title="Since"
        name={(o) =>
          new Date(Number(o.startedAt) * 1000).toLocaleString([], {
            dateStyle: "medium",
            timeStyle: "short",
          })
        }
        columns={[
          ...(single ? [] : [router]),
          {
            title: "Lasted",
            cell: ({ startedAt, endedAt }) =>
              endedAt === undefined ? (
                <Status color="red">Still away</Status>
              ) : (
                duration(Number(endedAt - startedAt))
              ),
          },
          {
            title: "Likely cause",
            cell: (o) => (o.endedAt === undefined ? "" : CAUSES[o.cause]),
          },
        ]}
      />
    </Section>
  );
}
