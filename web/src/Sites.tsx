import { Button, Card, EmptyState, Group, TextInput } from "@mantine/core";
import { IconMapPin, IconPlus, IconTemplate } from "@tabler/icons-react";
import { useContext, useState } from "react";
import {
  type Blueprint,
  ConfigState,
  type Device,
  type Site,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import { AddBlueprint } from "./Blueprint";
import { Connections } from "./Connections";
import { urgency } from "./Devices";
import { bitRate } from "./format";
import { needsReview } from "./Review";
import {
  Access,
  DownUp,
  FormDialog,
  Header,
  List,
  Section,
  Status,
} from "./ui";

export function Sites({
  sites,
  blueprints,
  devices,
  act,
  onAddRouter,
}: {
  sites: Site[];
  blueprints: Blueprint[];
  devices: Device[];
  act: Act;
  onAddRouter: (site: Site) => void;
}) {
  const [adding, setAdding] = useState<"site" | "blueprint">();
  const { whole, mayEdit } = useContext(Access);
  const add = (
    <Button
      className="edits"
      variant={sites.length > 0 ? "default" : "filled"}
      leftSection={<IconPlus size={18} />}
      onClick={() => setAdding("site")}
    >
      Add site
    </Button>
  );
  return (
    <>
      <Header
        title="Sites"
        about="Places with routers that share their Wi-Fi and networks"
      >
        {whole && sites.length > 0 && add}
      </Header>
      {sites.length === 0 && (
        <Card>
          <EmptyState
            icon={<IconMapPin />}
            title="Add your first site"
            description="A site is a place with routers, such as a home or an office. Once you have one, you can add routers to it."
          >
            <EmptyState.Actions>{add}</EmptyState.Actions>
          </EmptyState>
        </Card>
      )}
      {sites.length > 0 && (
        <Card padding={0}>
          <List
            items={sites
              .map((site) => ({
                ...site,
                devices: devices.filter((d) => d.siteId === site.id),
              }))
              .sort((a, b) => worst(a.devices) - worst(b.devices))}
            order="What needs attention"
            id={(s) => s.id}
            title="Name"
            name={(s) => s.name}
            href={(s) => `#sites/${s.id}`}
            icon={() => <IconMapPin size={20} stroke={1.6} />}
            columns={[
              {
                title: "Status",
                cell: ({ devices }) => <Health devices={devices} />,
              },
              {
                title: "Routers",
                cell: ({ devices }) => {
                  const approved = devices.filter((d) => d.approved);
                  const online = approved.filter((d) => d.online).length;
                  return approved.length === online
                    ? online
                    : `${online} of ${approved.length} online`;
                },
                by: (s) => s.devices.filter((d) => d.approved).length,
                descending: true,
              },
              {
                title: "Wi-Fi clients",
                cell: (s) => clients(s.devices),
                by: (s) => clients(s.devices),
                descending: true,
              },
              {
                title: "Internet",
                plain: true,
                cell: ({ devices }) =>
                  devices.some(isGateway) && (
                    <DownUp
                      down={bitRate(
                        sum(devices, (d) => d.summary?.receivedPerSec),
                      )}
                      up={bitRate(sum(devices, (d) => d.summary?.sentPerSec))}
                    />
                  ),
                by: ({ devices }) =>
                  sum(devices, (d) => d.summary?.receivedPerSec),
                descending: true,
              },
              {
                title: "Agent updates",
                minor: true,
                cell: (s) =>
                  `${s.autoUpdate ? "Automatic" : "By hand"}${s.rollingUpdates ? ", rolling" : ""}`,
              },
            ]}
            actions={(site) =>
              mayEdit(site.id) && (
                <Button
                  className="edits"
                  variant="subtle"
                  size="compact-sm"
                  aria-label={`Add router to ${site.name}`}
                  onClick={() => onAddRouter(site)}
                >
                  Add router
                </Button>
              )
            }
          />
        </Card>
      )}
      {whole && sites.length > 1 && (
        <Connections sites={sites} devices={devices} act={act} />
      )}
      {whole && (sites.length > 1 || blueprints.length > 0) && (
        <Section
          title="Blueprints"
          about="Wi-Fi and networks that several sites share. Change them once, and review all routers together."
          action={
            <Button
              className="edits"
              variant="light"
              style={{ flexShrink: 0 }}
              leftSection={<IconPlus size={18} />}
              onClick={() => setAdding("blueprint")}
            >
              Add blueprint
            </Button>
          }
        >
          <List
            items={blueprints}
            id={(b) => b.id}
            title="Name"
            name={(b) => b.name}
            icon={() => <IconTemplate size={20} stroke={1.6} />}
            href={(b) => `#blueprints/${b.id}`}
            columns={[
              {
                title: "Sites",
                cell: (b) => sites.filter((s) => s.blueprintId === b.id).length,
              },
            ]}
          />
        </Section>
      )}
      {adding === "site" && (
        <AddSite act={act} onClose={() => setAdding(undefined)} />
      )}
      {adding === "blueprint" && (
        <AddBlueprint
          sites={sites}
          act={act}
          onClose={() => setAdding(undefined)}
        />
      )}
    </>
  );
}

const worst = (devices: Device[]) => Math.min(2, ...devices.map(urgency));

const isGateway = ({ accessPoint, summary }: Device) =>
  !accessPoint && summary?.receivedPerSec !== undefined;

/** Of the gateways, as access points send the same traffic through them. */
const sum = (devices: Device[], rate: (d: Device) => number | undefined) =>
  devices.filter(isGateway).reduce((n, d) => n + (rate(d) ?? 0), 0);

const clients = (devices: Device[]) =>
  devices.reduce((n, d) => n + (d.summary?.wifiClients ?? 0), 0);

/** Everything that needs attention at a site, the worst first. */
export function Health({ devices }: { devices: Device[] }) {
  const approved = devices.filter((d) => d.approved);
  const failed = (d: Device) =>
    [ConfigState.FAILED, ConfigState.BLOCKED].includes(d.config);
  const problems = [
    ["red", approved.filter((d) => !d.online), "offline"],
    ["red", approved.filter(failed), "not configured"],
    ["orange", devices.filter((d) => !d.approved), "to approve"],
    [
      "orange",
      approved.filter((d) => needsReview(d) && !failed(d)),
      "to review",
    ],
    ["orange", approved.filter((d) => d.vulnerable), "with a security hole"],
  ] as const;
  const found = problems.filter(([, { length }]) => length > 0);
  if (devices.length === 0) return <Status color="gray">No routers</Status>;
  if (found.length === 0) return <Status color="green">All online</Status>;
  return (
    <Group gap="0 12px">
      {found.map(([color, { length }, what]) => (
        <Status key={what} color={color}>
          {length} {what}
        </Status>
      ))}
    </Group>
  );
}

function AddSite({ act, onClose }: { act: Act; onClose: () => void }) {
  const [name, setName] = useState("");
  return (
    <FormDialog
      title="Add site"
      save="Add site"
      act={act}
      action={() => api.addSite(name.trim())}
      onClose={onClose}
      onSaved={onClose}
    >
      <TextInput
        label="Name"
        placeholder="Office"
        required
        pattern=".*\S.*"
        maxLength={64}
        autoComplete="off"
        data-autofocus
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
    </FormDialog>
  );
}
