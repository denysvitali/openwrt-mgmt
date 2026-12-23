import {
  Badge,
  Button,
  Card,
  Center,
  Chip,
  EmptyState,
  Group,
  NativeSelect,
  Stack,
  Text,
  TextInput,
  Tooltip,
} from "@mantine/core";
import {
  IconAlertTriangle,
  IconMapPin,
  IconPlus,
  IconRouter,
  IconSearch,
} from "@tabler/icons-react";
import { type ReactNode, useRef, useState } from "react";
import {
  AgentUpdate,
  type Device,
  type Site,
  type Summary,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import { AgentBadge } from "./Agent";
import type { Act } from "./App";
import * as api from "./api";
import { ago, bitRate, percent } from "./format";
import { ConfigBadge, needsReview } from "./Review";
import {
  ErrorNotice,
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

const ALL = { label: "All", test: (_: Device) => true };
const FILTERS = [
  ALL,
  { label: "Online", test: (d: Device) => d.online },
  { label: "Offline", test: (d: Device) => !d.online },
  { label: "To review", test: needsReview },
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
  const [filter, setFilter] = useState(ALL);
  const [search, setSearch] = useState("");
  const [chosenSite, setSite] = useState("");
  // An id, so the dialog goes away with its router, whoever removed it.
  const [rejecting, setRejecting] = useState<bigint>();
  const searchInput = useRef<HTMLInputElement>(null);

  const pending = devices.filter((d) => !d.approved);
  const approved = devices.filter((d) => d.approved);
  const site = sites.some((s) => s.name === chosenSite) ? chosenSite : "";
  const found = approved.filter(
    (d) => (!site || d.site === site) && matches(d, search),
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
                onChange={(event) => setSearch(event.target.value)}
              />
              {sites.length > 1 && (
                <NativeSelect
                  aria-label="Site"
                  value={site}
                  onChange={(event) => setSite(event.target.value)}
                  data={[
                    { value: "", label: "All sites" },
                    ...sites.map((s) => ({ value: s.name, label: s.name })),
                  ]}
                />
              )}
            </Group>
            <Chip.Group
              value={filter.label}
              onChange={(label) =>
                setFilter(FILTERS.find((f) => f.label === label) ?? ALL)
              }
            >
              <Group gap="xs">
                {FILTERS.map((f) => {
                  const count = found.filter(f.test).length;
                  // The rest would only be noise.
                  if (!count && f !== ALL && f !== filter) return null;
                  return (
                    <Chip
                      key={f.label}
                      value={f.label}
                      size="sm"
                      variant="light"
                    >
                      {f.label} {count}
                    </Chip>
                  );
                })}
              </Group>
            </Chip.Group>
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
                      setFilter(ALL);
                      setSearch("");
                      setSite("");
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
  const sum = (value: (summary: Summary) => number | undefined) =>
    devices.reduce((n, d) => n + ((d.summary && value(d.summary)) ?? 0), 0);
  return (
    <Stats>
      <Stat label="Online" value={online} about={`of ${devices.length}`} />
      <Stat label="Wi-Fi clients" value={sum((s) => s.wifiClients)} />
      <Stat label="Download" value={bitRate(sum((s) => s.receivedPerSec))} />
      <Stat label="Upload" value={bitRate(sum((s) => s.sentPerSec))} />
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

const RouterList = ({ devices }: { devices: Device[] }) => (
  <List
    items={devices}
    id={(d) => d.id}
    title="Name"
    name={nameOf}
    href={(d) => `#routers/${d.id}`}
    icon={() => <IconRouter size={20} stroke={1.6} />}
    badge={(d) => (
      <>
        {d.agentUpdate !== AgentUpdate.MANUAL && <ConfigBadge device={d} />}
        <AgentBadge device={d} />
      </>
    )}
    columns={[
      { title: "Status", cell: (d) => <OnlineStatus device={d} /> },
      { title: "Model", cell: (d) => d.model },
      { title: "Site", cell: (d) => d.site },
      {
        title: "Processor",
        cell: ({ summary }) =>
          summary?.cpu !== undefined && (
            <Used label="Processor" value={summary.cpu} />
          ),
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
      },
      { title: "Clients", cell: ({ summary }) => summary?.wifiClients },
      {
        title: "Internet",
        cell: ({ summary }) =>
          summary?.receivedPerSec !== undefined &&
          `↓ ${bitRate(summary.receivedPerSec)} ↑ ${bitRate(summary.sentPerSec ?? 0)}`,
      },
      {
        title: "OpenWrt",
        cell: (d) =>
          d.vulnerable ? (
            <Vulnerable>{d.openwrtRelease}</Vulnerable>
          ) : (
            d.openwrtRelease
          ),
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
      action={() => api.remove(device.id)}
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
