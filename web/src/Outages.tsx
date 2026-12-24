import { Anchor, Button, Group, Text } from "@mantine/core";
import { useState } from "react";
import {
  type Device,
  type Outage,
  OutageCause,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import { availability, dateTime, duration } from "./format";
import {
  type Column,
  ErrorNotice,
  List,
  nameOf,
  Section,
  Status,
  useLoad,
} from "./ui";

const DAYS = 30;
/** The worst of them. The rest is shown on demand. */
const SHARES = 8;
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
  const [all, setAll] = useState(false);
  const single = devices.length === 1;
  const name = (id: bigint) => {
    const device = devices.find((d) => d.id === id);
    return device ? nameOf(device) : "Former router";
  };
  const shares = (data?.availability.filter((a) => a.share < 1) ?? []).sort(
    (a, b) => a.share - b.share,
  );
  // What is still going on comes first, then the newest.
  const outages = (data?.outages ?? []).toSorted(
    (a, b) => Number(b.endedAt === undefined) - Number(a.endedAt === undefined),
  );
  const router: Column<Outage> = {
    title: "Router",
    plain: true,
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
      {shares.length > 0 && (
        <Group gap="6px 20px">
          <Text size="sm" c="dimmed">
            Online
          </Text>
          {(all ? shares : shares.slice(0, SHARES)).map(
            ({ deviceId, share }) => (
              <Status
                key={deviceId}
                color={share < 0.95 ? "red" : share < 0.99 ? "orange" : "green"}
              >
                {!single && <span>{name(deviceId)}</span>}
                <strong className="number">{availability(share)}</strong>
              </Status>
            ),
          )}
          {!all && shares.length > SHARES && (
            <Button
              variant="subtle"
              size="compact-sm"
              onClick={() => setAll(true)}
            >
              {shares.length - SHARES} more
            </Button>
          )}
        </Group>
      )}
      <List
        items={outages}
        id={(o) => `${o.deviceId} ${o.startedAt}`}
        title="Since"
        name={(o) => dateTime(o.startedAt)}
        columns={[
          ...(single ? [] : [router]),
          {
            title: "Lasted",
            cell: ({ startedAt, endedAt }) =>
              endedAt === undefined ? (
                <Status color="red">
                  Still away,{" "}
                  {duration(Math.max(0, Date.now() / 1000 - Number(startedAt)))}
                </Status>
              ) : (
                duration(Number(endedAt - startedAt))
              ),
          },
          {
            title: "Likely cause",
            plain: true,
            cell: (o) => (o.endedAt === undefined ? "" : CAUSES[o.cause]),
          },
        ]}
      />
    </Section>
  );
}
