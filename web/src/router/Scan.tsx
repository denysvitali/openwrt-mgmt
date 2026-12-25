import { Alert, Button, Text } from "@mantine/core";
import { IconWifi } from "@tabler/icons-react";
import { useState } from "react";
import type {
  Device,
  DeviceDetail,
  Neighborhood,
} from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "../api";
import { band, channelOf, dbm, percent } from "../format";
import { Dialog, ErrorNotice, List, Section, Status, useAction } from "../ui";

/** Other Wi-Fi networks around the router, when someone asks for them. */
export function Scan({
  device,
  detail,
  onClose,
}: {
  device: Device;
  detail: DeviceDetail;
  onClose: () => void;
}) {
  const [found, setFound] = useState<Neighborhood>();
  const { busy, error, run } = useAction();
  const accessPoints = detail.report?.accessPoints ?? [];
  const networks = found?.scan?.networks ?? [];
  const failed = (found?.scan?.failed ?? []).map((name) => {
    const ap = accessPoints.find((a) => a.interface === name);
    return ap ? band(ap.frequencyMhz) : name;
  });
  const bands = [...new Set(networks.map((n) => band(n.frequencyMhz)))].sort();
  return (
    <Dialog title="Networks nearby" kind="wide" onClose={onClose}>
      <Text c="dimmed" size="sm">
        One radio after the other leaves its channel to listen on all others.
        That interrupts the Wi-Fi again and again for up to 40 seconds, also for
        you if you use it.
      </Text>
      <Button
        className="edits"
        style={{ alignSelf: "flex-start" }}
        variant={found ? "default" : "filled"}
        loading={busy}
        onClick={() => run(async () => setFound(await api.scan(device.id)))}
      >
        {found ? "Scan again" : "Scan now"}
      </Button>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {failed.length > 0 && (
        <Alert color="orange" role="status">
          The radio for {failed.join(" and ")} cannot scan right now. Some never
          can while they are in use, or have to watch their channel for radar.
        </Alert>
      )}
      {found && networks.length === 0 && failed.length === 0 && (
        <Text>No other networks were found.</Text>
      )}
      {bands.map((name) => {
        const here = networks.filter((n) => band(n.frequencyMhz) === name);
        const used = accessPoints
          .filter((a) => band(a.frequencyMhz) === name)
          .map((a) => a.channel);
        const same = here.filter((n) =>
          used.includes(channelOf(n.frequencyMhz)),
        );
        return (
          <Section
            key={name}
            title={`${name} (${here.length})`}
            about={
              used.length > 0 &&
              `${same.length} on the router's own channel ${used[0]}`
            }
          >
            <List
              items={here}
              id={(n) => n.bssid}
              title="Name"
              name={(n) => n.ssid || "Hidden network"}
              icon={() => <IconWifi size={18} />}
              columns={[
                { title: "Signal", cell: (n) => dbm(n.signalDbm) },
                {
                  title: "Channel",
                  cell: (n) => {
                    const channel = channelOf(n.frequencyMhz);
                    return used.includes(channel) ? (
                      <Status color="orange">{`${channel}, same`}</Status>
                    ) : (
                      channel
                    );
                  },
                },
                {
                  title: "From",
                  cell: (n) =>
                    found?.routers[n.bssid] !== undefined ? (
                      <Status color="green">This site</Status>
                    ) : (
                      n.bssid
                    ),
                },
                {
                  title: "Clients",
                  cell: (n) => n.stations,
                },
                {
                  title: "Channel in use",
                  cell: (n) =>
                    n.channelUse !== undefined && percent(n.channelUse),
                },
                {
                  title: "Security",
                  plain: true,
                  cell: (n) => (n.encrypted ? "Encrypted" : "Open"),
                },
              ]}
            />
          </Section>
        );
      })}
    </Dialog>
  );
}
