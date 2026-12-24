import { Button } from "@mantine/core";
import type { Device } from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "../api";
import { ClientList } from "../Clients";
import { ErrorNotice, Section, useLoad } from "../ui";
import type { TabProps } from "./Edit";

export function Clients({
  device,
  devices,
  act,
  loadedAt,
}: TabProps & { devices: Device[]; loadedAt?: Date }) {
  const { data, error } = useLoad(api.clients, [loadedAt]);
  const clients = data?.clients.filter((c) => c.deviceId === device.id) ?? [];
  return (
    <Section
      title={`Clients${clients.length ? ` (${clients.length})` : ""}`}
      about={
        !device.online
          ? "The router is offline."
          : data && clients.length === 0
            ? "Nothing uses this router right now."
            : "What is connected to this router"
      }
      action={
        <Button component="a" href="#clients" variant="default">
          All clients
        </Button>
      }
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      <ClientList
        clients={clients}
        devices={[device]}
        routers={devices}
        act={act}
      />
    </Section>
  );
}
