import {
  Badge,
  Button,
  Card,
  Center,
  EmptyState,
  Group,
  Stack,
  Text,
  Tooltip,
  VisuallyHidden,
} from "@mantine/core";
import { useMediaQuery } from "@mantine/hooks";
import {
  IconAccessPoint,
  IconAlertTriangle,
  IconMapPin,
  IconPlus,
  IconRouter,
} from "@tabler/icons-react";
import { type ReactNode, useContext, useState } from "react";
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
import { announce } from "./announce";
import * as api from "./api";
import { ago, bitRate, percent } from "./format";
import { OpenwrtBadge } from "./Openwrt";
import { ConfigBadge, needsReview } from "./Review";
import {
  Access,
  DownUp,
  ErrorNotice,
  type Filter,
  FormDialog,
  Header,
  Key,
  List,
  NoMatches,
  nameOf,
  Section,
  Share,
  Stat,
  Stats,
  Status,
  Toolbar,
  useAction,
  useFilters,
  useIsMobile,
  Way,
} from "./ui";

/** In a way that hardly anyone wants. Port forwards alone are fine. */
export function isExposed({ openings }: Device) {
  return openings.some((o) => o.kind === OpeningKind.RISKY);
}

const FILTERS: Filter<Device>[] = [
  { label: "All", test: () => true },
  { label: "Online", test: (d) => d.online },
  { label: "Offline", test: (d) => !d.online },
  { label: "To review", test: needsReview },
  { label: "Open from outside", test: isExposed },
  { label: "Needs update", test: (d) => d.vulnerable },
];

export function matches(device: Device, search: string) {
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
  const { filter, search, site: siteId } = useFilters(FILTERS);
  // An id, so the dialog goes away with its router, whoever removed it.
  const [rejecting, setRejecting] = useState<bigint>();

  const pending = devices.filter((d) => !d.approved);
  const approved = devices.filter((d) => d.approved);
  const site = sites.find((s) => String(s.id) === siteId);
  const { mayEdit } = useContext(Access);
  const found = approved.filter(
    (d) => (!site || d.siteId === site.id) && matches(d, search),
  );
  const shown = found.filter(filter.test);
  const target = pending.find((d) => d.id === rejecting);
  const add = (
    <Button
      className="edits"
      // Something for once in a while, unless there is nothing else to do.
      variant={devices.length > 0 ? "default" : "filled"}
      leftSection={<IconPlus size={18} />}
      onClick={onAddRouter}
    >
      Add router
    </Button>
  );

  return (
    <>
      <Header title="Routers">{devices.length > 0 && add}</Header>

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
              {
                title: "Model",
                plain: true,
                cell: (d) => d.model || "Unknown",
              },
              { title: "Site", plain: true, cell: (d) => d.site },
              {
                title: "Key",
                plain: true,
                cell: (d) => <Key id={`key-${d.id}`} value={d.fingerprint} />,
              },
            ]}
            actions={(d) =>
              mayEdit(d.siteId) && (
                <Decide
                  device={d}
                  act={act}
                  onReject={() => setRejecting(d.id)}
                />
              )
            }
          />
        </Section>
      )}

      {approved.length > 0 && <Totals devices={approved} />}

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
          <Toolbar
            what="routers"
            by="name, model, key or target"
            sites={sites}
            filters={FILTERS}
            items={found}
          />
          {shown.length > 0 ? (
            <Card padding={0}>
              <RouterList devices={shown} />
            </Card>
          ) : (
            <NoMatches what="routers" />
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
  const mobile = useIsMobile();
  const online = devices.filter((d) => d.online).length;
  // What access points pass on is counted at the gateway.
  const gateways = devices.filter((d) => !d.accessPoint);
  const sum = (
    devices: Device[],
    value: (summary: Summary) => number | undefined,
  ) => devices.reduce((n, d) => n + ((d.summary && value(d.summary)) ?? 0), 0);
  const down = bitRate(sum(gateways, (s) => s.receivedPerSec));
  const up = bitRate(sum(gateways, (s) => s.sentPerSec));
  return (
    <Stats>
      <Stat
        label="Online"
        value={online}
        about={
          online < devices.length ? (
            <Status color="red">{devices.length - online} offline</Status>
          ) : (
            `of ${devices.length}`
          )
        }
      />
      <Stat label="Wi-Fi clients" value={sum(devices, (s) => s.wifiClients)} />
      {gateways.length > 0 &&
        (mobile ? (
          <Stat
            label="Internet"
            value={
              <Text span size="sm" fw={600} display="block" lh="14px">
                <Way arrow="↓" name="Down" value={down} />
                <br />
                <Way arrow="↑" name="Up" value={up} />
              </Text>
            }
          />
        ) : (
          <>
            <Stat label="Download" value={down} />
            <Stat label="Upload" value={up} />
          </>
        ))}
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
          onClick={async () => {
            if (await run(() => act(() => api.approve(device.id))))
              announce(`${name} is approved`);
          }}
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
  isExposed(device) && (
    <Status color="orange">
      {device.networkInFront
        ? "Open to the network in front"
        : "Open to the internet"}
    </Status>
  );

/** The details are on the Wi-Fi page. */
export const ChannelOverlap = ({ device }: { device: Device }) =>
  device.channelOverlap && (
    <Status color="orange">2.4 GHz channels overlap</Status>
  );

/** The details are on the Wi-Fi page. */
export const SilentWifi = ({ device }: { device: Device }) =>
  device.silentWifi.length > 0 && (
    <Status color="orange">Wi-Fi not on the air</Status>
  );

/**
 * What is going on with a router. While it is offline, only why it may be gone, or what
 * waits for it: nothing else can happen until it is back.
 */
function Badges({ device }: { device: Device }) {
  const { online, agentUpdate, openwrtUpgrade } = device;
  if (!online && openwrtUpgrade) return <OpenwrtBadge device={device} />;
  const updating = [AgentUpdate.SILENT, AgentUpdate.RUNNING];
  if (!online && updating.includes(agentUpdate))
    return <AgentBadge device={device} />;
  return (
    <>
      {agentUpdate !== AgentUpdate.MANUAL && <ConfigBadge device={device} />}
      {online && <AgentBadge device={device} />}
      <OpenwrtBadge device={device} />
    </>
  );
}

const SlowCable = ({ device }: { device: Device }) =>
  device.slowCable && <Status color="orange">Cable slower than before</Status>;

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
    <IconAccessPoint
      size={size}
      stroke={1.6}
      role="img"
      aria-label="Access point"
    />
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
    device.silentWifi.length > 0 ||
    device.slowCable
  )
    return 0;
  return needsReview(device) || agentUpdate === AgentUpdate.MANUAL || vulnerable
    ? 1
    : 2;
}

/** Small screens only show how much is used from here on. */
const SCARCE = 0.9;

export function RouterList({ devices }: { devices: Device[] }) {
  const oneSite = new Set(devices.map((d) => d.siteId)).size === 1;
  // Between a phone and a large screen, names and warnings need its room.
  const narrow = useMediaQuery(
    "(min-width: 48em) and (max-width: 75em)",
    false,
    {
      getInitialValueInEffect: false,
    },
  );
  return (
    <List
      items={[...devices].sort((a, b) => urgency(a) - urgency(b))}
      order="What needs attention"
      id={(d) => d.id}
      title="Name"
      name={nameOf}
      href={(d) => `#routers/${d.id}`}
      icon={(d) => <RouterIcon device={d} />}
      badge={(d) => <Badges device={d} />}
      columns={[
        {
          title: "Status",
          cell: (d) => (
            <div className="router-status">
              <OnlineStatus device={d} />
              {d.online && (
                <>
                  <Exposed device={d} />
                  <SilentWifi device={d} />
                  <SlowCable device={d} />
                </>
              )}
            </div>
          ),
          by: (d) => (d.online ? 0 : 1 + d.secondsSinceSeen),
          descending: true,
        },
        ...(narrow
          ? []
          : [
              {
                title: "Model",
                plain: true,
                cell: (d: Device) => d.model,
                by: (d: Device) => d.model,
                minor: true,
              },
            ]),
        ...(oneSite
          ? []
          : [
              {
                title: "Site",
                plain: true,
                cell: (d: Device) => d.site,
                by: (d: Device) => d.site,
              },
            ]),
        {
          title: "Processor",
          cell: ({ summary }) =>
            summary?.cpu !== undefined && <Used value={summary.cpu} />,
          by: ({ summary }) => summary?.cpu,
          minor: ({ summary }) => (summary?.cpu ?? 0) <= SCARCE,
          descending: true,
        },
        {
          title: "Memory",
          cell: ({ summary }) =>
            summary && (
              <Used value={summary.memoryUsed / summary.memoryTotal} />
            ),
          by: ({ summary }) =>
            summary && summary.memoryUsed / summary.memoryTotal,
          minor: ({ summary }) =>
            !summary || summary.memoryUsed / summary.memoryTotal <= SCARCE,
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
          plain: true,
          cell: (d) => {
            const [down, up] = rates(d);
            return (
              down !== undefined && (
                <DownUp down={bitRate(down)} up={bitRate(up ?? 0)} />
              )
            );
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
            d.vulnerable && d.online ? (
              <Vulnerable>{d.openwrtRelease}</Vulnerable>
            ) : (
              d.openwrtRelease
            ),
          by: (d) => d.openwrtRelease,
          minor: (d) => !d.vulnerable || !d.online,
        },
      ]}
    />
  );
}

const Used = ({ value }: { value: number }) => (
  <span className="used">
    {percent(value)}
    <Share value={value} />
  </span>
);

/** A button, as fingers and keyboards only reach the reason through one. */
export const Vulnerable = ({ children }: { children: ReactNode }) => (
  <Tooltip
    label="Has a security hole in the web interface. Update OpenWrt to 25.12.7 or newer."
    multiline
    maw={260}
    events={{ hover: true, focus: true, touch: true }}
  >
    <Badge
      component="button"
      type="button"
      color="orange"
      miw="max-content"
      style={{ cursor: "help" }}
      leftSection={<IconAlertTriangle size={12} />}
    >
      {children}
      <VisuallyHidden> has a security hole</VisuallyHidden>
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
