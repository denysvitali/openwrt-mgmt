import {
  Badge,
  Button,
  Card,
  Center,
  EmptyState,
  Group,
  NativeSelect,
  Stack,
  Text,
  TextInput,
  Tooltip,
} from "@mantine/core";
import {
  IconAccessPoint,
  IconAlertTriangle,
  IconMapPin,
  IconPlus,
  IconRouter,
  IconSearch,
} from "@tabler/icons-react";
import { type ReactNode, useRef, useState } from "react";
import {
  AgentUpdate,
  ConfigState,
  type Device,
  type Opening,
  OpeningKind,
  type Site,
  type Summary,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import { AgentBadge } from "./Agent";
import type { Act } from "./App";
import * as api from "./api";
import { ago, bitRate, downUp, percent } from "./format";
import { OpenwrtBadge } from "./Openwrt";
import { ConfigBadge, needsReview } from "./Review";
import {
  ErrorNotice,
  type Filter,
  Filters,
  FormDialog,
  Header,
  Key,
  List,
  nameOf,
  Section,
  Share,
  Stat,
  Stats,
  Status,
  useAction,
} from "./ui";
import { setParams, useView } from "./view";

/** In a way that hardly anyone wants. Port forwards alone are fine. */
function isExposed({ openings }: Device) {
  return openings.some((o) => o.kind === OpeningKind.RISKY);
}

const ALL: Filter<Device> = { label: "All", test: () => true };
const FILTERS = [
  ALL,
  { label: "Online", test: (d: Device) => d.online },
  { label: "Offline", test: (d: Device) => !d.online },
  { label: "To review", test: needsReview },
  { label: "Open to the internet", test: isExposed },
  { label: "Needs update", test: (d: Device) => d.vulnerable },
];

function matches(device: Device, search: string) {
  const text = search.trim().toLowerCase();
  return (
    [device.hostname, device.model, device.openwrtTarget].some((value) =>
      value.toLowerCase().includes(text),
    ) || device.fingerprint.includes(text.replace(/\s/g, ""))
  );
}

export function Devices({
  devices,
  sites,
  act,
  onAddRouter,
}: {
  devices: Device[];
  sites: Site[];
  act: Act;
  onAddRouter: () => void;
}) {
  const { params } = useView();
  const filter = FILTERS.find((f) => f.label === params.get("filter")) ?? ALL;
  const search = params.get("search") ?? "";
  // An id, so the dialog goes away with its router, whoever removed it.
  const [rejecting, setRejecting] = useState<bigint>();
  const searchInput = useRef<HTMLInputElement>(null);

  const pending = devices.filter((d) => !d.approved);
  const approved = devices.filter((d) => d.approved);
  const site = sites.find((s) => String(s.id) === params.get("site"));
  const found = approved.filter(
    (d) => (!site || d.siteId === site.id) && matches(d, search),
  );
  const shown = found.filter(filter.test);
  const target = pending.find((d) => d.id === rejecting);
  const add = (
    <Button
      className="edits"
      leftSection={<IconPlus size={18} />}
      onClick={onAddRouter}
    >
      Add router
    </Button>
  );

  return (
    <>
      <Header title="Routers">{devices.length > 0 && add}</Header>

      {approved.length > 0 && <Totals devices={approved} />}

      {pending.length > 0 && (
        <Section
          title={
            <Group gap="xs">
              Waiting for approval
              <Badge color="orange">{pending.length}</Badge>
            </Group>
          }
          about="Approve only routers that you added yourself."
        >
          <List
            items={pending}
            id={(d) => d.id}
            title="Name"
            name={nameOf}
            icon={() => <IconRouter size={20} stroke={1.6} />}
            columns={[
              { title: "Model", cell: (d) => d.model || "Unknown" },
              { title: "Site", cell: (d) => d.site },
              {
                title: "Key",
                cell: (d) => <Key id={`key-${d.id}`} value={d.fingerprint} />,
              },
            ]}
            actions={(d) => (
              <Decide
                device={d}
                act={act}
                onReject={() => setRejecting(d.id)}
              />
            )}
          />
        </Section>
      )}

      {devices.length === 0 && (
        <Card>
          <EmptyState
            icon={sites.length ? <IconRouter /> : <IconMapPin />}
            title={sites.length ? "No routers yet" : "Add a site first"}
            description={
              sites.length
                ? "Add your first router to see its status here."
                : "A site is a place with routers, such as your home. Every router belongs to one."
            }
          >
            <EmptyState.Actions>
              {sites.length ? (
                add
              ) : (
                <Button component="a" href="#sites">
                  Go to sites
                </Button>
              )}
            </EmptyState.Actions>
          </EmptyState>
        </Card>
      )}

      {approved.length > 0 && (
        <>
          <Stack gap="sm">
            <Group gap="sm">
              <TextInput
                ref={searchInput}
                type="search"
                flex="1 1 200px"
                leftSection={<IconSearch size={18} />}
                aria-label="Search by name, model, key or target"
                placeholder="Search routers"
                value={search}
                onChange={(event) => setParams({ search: event.target.value })}
              />
              {sites.length > 1 && (
                <NativeSelect
                  aria-label="Site"
                  value={String(site?.id ?? "")}
                  onChange={(event) => setParams({ site: event.target.value })}
                  data={[
                    { value: "", label: "All sites" },
                    ...sites.map((s) => ({
                      value: String(s.id),
                      label: s.name,
                    })),
                  ]}
                />
              )}
            </Group>
            <Filters
              filters={FILTERS}
              items={found}
              chosen={filter}
              onChange={({ label }) =>
                setParams({ filter: label === ALL.label ? "" : label })
              }
            />
          </Stack>
          {shown.length > 0 ? (
            <Card padding={0}>
              <RouterList devices={shown} />
            </Card>
          ) : (
            <Card>
              <EmptyState icon={<IconSearch />} title="No matching routers">
                <EmptyState.Actions>
                  <Button
                    variant="default"
                    onClick={() => {
                      setParams({ filter: "", search: "", site: "" });
                      searchInput.current?.focus();
                    }}
                  >
                    Clear filters
                  </Button>
                </EmptyState.Actions>
              </EmptyState>
            </Card>
          )}
        </>
      )}

      {target && (
        <RemoveRouter
          key={target.id}
          device={target}
          act={act}
          onClose={() => setRejecting(undefined)}
        />
      )}
    </>
  );
}

/** All routers together. */
function Totals({ devices }: { devices: Device[] }) {
  const online = devices.filter((d) => d.online).length;
  // What access points pass on is counted at the gateway.
  const gateways = devices.filter((d) => !d.accessPoint);
  const sum = (
    devices: Device[],
    value: (summary: Summary) => number | undefined,
  ) => devices.reduce((n, d) => n + ((d.summary && value(d.summary)) ?? 0), 0);
  return (
    <Stats>
      <Stat label="Online" value={online} about={`of ${devices.length}`} />
      <Stat label="Wi-Fi clients" value={sum(devices, (s) => s.wifiClients)} />
      {gateways.length > 0 && (
        <>
          <Stat
            label="Download"
            value={bitRate(sum(gateways, (s) => s.receivedPerSec))}
          />
          <Stat
            label="Upload"
            value={bitRate(sum(gateways, (s) => s.sentPerSec))}
          />
        </>
      )}
    </Stats>
  );
}

function Decide({
  device,
  act,
  onReject,
}: {
  device: Device;
  act: Act;
  onReject: () => void;
}) {
  const { busy, error, run } = useAction();
  const name = nameOf(device);
  return (
    <>
      <Group className="edits" gap="xs">
        <Button
          variant="default"
          size="compact-sm"
          aria-label={`Reject ${name}`}
          aria-describedby={`key-${device.id}`}
          disabled={busy}
          onClick={onReject}
        >
          Reject
        </Button>
        <Button
          size="compact-sm"
          aria-label={`Approve ${name}`}
          aria-describedby={`key-${device.id}`}
          loading={busy}
          onClick={() => run(() => act(() => api.approve(device.id)))}
        >
          Approve
        </Button>
      </Group>
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </>
  );
}

export const OnlineStatus = ({ device }: { device: Device }) => (
  <Status color={device.online ? "green" : "red"}>
    {device.online ? "Online" : `Seen ${ago(device.secondsSinceSeen)}`}
  </Status>
);

/** The details are on the firewall page. */
export const Exposed = ({ device }: { device: Device }) =>
  isExposed(device) && <Status color="orange">Open to the internet</Status>;

/** The details are on the Wi-Fi page. */
export const SilentWifi = ({ device }: { device: Device }) =>
  device.silentWifi.length > 0 && (
    <Status color="orange">Wi-Fi not on the air</Status>
  );

const OPENING_COLORS: Partial<Record<OpeningKind, string>> = {
  [OpeningKind.RISKY]: "orange",
  [OpeningKind.PORT]: "green",
};

export const OpeningStatus = ({ opening }: { opening: Opening }) => (
  <Status color={OPENING_COLORS[opening.kind] ?? "gray"}>{opening.text}</Status>
);

export const RouterIcon = ({
  device,
  size = 20,
}: {
  device: Device;
  size?: number;
}) =>
  device.accessPoint ? (
    <IconAccessPoint size={size} stroke={1.6} />
  ) : (
    <IconRouter size={size} stroke={1.6} />
  );

/** From the internet to the clients and back. */
const rates = ({ accessPoint, summary }: Device) =>
  // Its cable only shows what is for the access point itself.
  accessPoint
    ? [summary?.wifiDownloadPerSec, summary?.wifiUploadPerSec]
    : [summary?.receivedPerSec, summary?.sentPerSec];

/** From 0, for what does not work, to 2 for what is fine. */
export function urgency(device: Device) {
  const { approved, online, config, agentUpdate, vulnerable } = device;
  if (
    !approved ||
    !online ||
    [ConfigState.FAILED, ConfigState.BLOCKED].includes(config) ||
    agentUpdate === AgentUpdate.FAILED ||
    device.silentWifi.length > 0
  )
    return 0;
  return needsReview(device) || agentUpdate === AgentUpdate.MANUAL || vulnerable
    ? 1
    : 2;
}

export const RouterList = ({
  devices,
  inSite,
}: {
  devices: Device[];
  /** On the page of their site. */
  inSite?: boolean;
}) => (
  <List
    items={[...devices].sort((a, b) => urgency(a) - urgency(b))}
    order="What needs attention"
    id={(d) => d.id}
    title="Name"
    name={nameOf}
    href={(d) => `#routers/${d.id}`}
    icon={(d) => <RouterIcon device={d} />}
    badge={(d) => (
      <>
        {d.agentUpdate !== AgentUpdate.MANUAL && <ConfigBadge device={d} />}
        <AgentBadge device={d} />
        <OpenwrtBadge device={d} />
      </>
    )}
    columns={[
      {
        title: "Status",
        cell: (d) => (
          <Stack gap={0} align="flex-start">
            <OnlineStatus device={d} />
            <Exposed device={d} />
            <SilentWifi device={d} />
          </Stack>
        ),
        by: (d) => (d.online ? 0 : 1 + d.secondsSinceSeen),
        descending: true,
      },
      { title: "Model", cell: (d) => d.model, by: (d) => d.model },
      ...(inSite
        ? []
        : [
            {
              title: "Site",
              cell: (d: Device) => d.site,
              by: (d: Device) => d.site,
            },
          ]),
      {
        title: "Processor",
        cell: ({ summary }) =>
          summary?.cpu !== undefined && (
            <Used label="Processor" value={summary.cpu} />
          ),
        by: ({ summary }) => summary?.cpu,
        descending: true,
      },
      {
        title: "Memory",
        cell: ({ summary }) =>
          summary && (
            <Used
              label="Memory"
              value={summary.memoryUsed / summary.memoryTotal}
            />
          ),
        by: ({ summary }) =>
          summary && summary.memoryUsed / summary.memoryTotal,
        descending: true,
      },
      {
        title: "Clients",
        cell: ({ summary }) => summary?.wifiClients,
        by: ({ summary }) => summary?.wifiClients,
        descending: true,
      },
      {
        title: "Traffic",
        cell: (d) => {
          const [down, up] = rates(d);
          return down !== undefined && downUp(bitRate(down), bitRate(up ?? 0));
        },
        by: (d) => {
          const [down, up] = rates(d);
          return down !== undefined ? down + (up ?? 0) : undefined;
        },
        descending: true,
      },
      {
        title: "OpenWrt",
        cell: (d) =>
          d.vulnerable ? (
            <Vulnerable>{d.openwrtRelease}</Vulnerable>
          ) : (
            d.openwrtRelease
          ),
        by: (d) => d.openwrtRelease,
      },
    ]}
  />
);

const Used = ({ label, value }: { label: string; value: number }) => (
  <span className="used">
    {percent(value)}
    <Share label={label} value={value} />
  </span>
);

export const Vulnerable = ({ children }: { children: ReactNode }) => (
  <Tooltip
    label="Has a security hole in the web interface. Update OpenWrt to 25.12.7."
    multiline
    maw={260}
  >
    <Badge color="orange" leftSection={<IconAlertTriangle size={12} />}>
      {children}
    </Badge>
  </Tooltip>
);

export function RemoveRouter({
  device,
  act,
  onClose,
}: {
  device: Device;
  act: Act;
  onClose: () => void;
}) {
  const verb = device.approved ? "Remove" : "Reject";
  return (
    <FormDialog
      title={`${verb} router?`}
      save={`${verb} router`}
      danger
      act={act}
      action={async () => {
        await api.remove(device.id);
        // Its page is gone.
        if (device.approved) location.hash = "#routers";
      }}
      onClose={onClose}
      onSaved={onClose}
    >
      <Center>
        <Stack gap={4} align="center">
          <Text fw={650}>{nameOf(device)}</Text>
          <Text c="dimmed">{device.site}</Text>
          <Key value={device.fingerprint} />
        </Stack>
      </Center>
      <Text>
        The router keeps its current config. To manage it here again, you have
        to add it with a new token.
      </Text>
    </FormDialog>
  );
}
