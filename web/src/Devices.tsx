import {
  Badge,
  Button,
  Card,
  Center,
  Chip,
  EmptyState,
  Group,
  NativeSelect,
  Progress,
  SimpleGrid,
  Stack,
  Text,
  TextInput,
  ThemeIcon,
  Title,
} from "@mantine/core";
import {
  IconAlertTriangle,
  IconCheck,
  IconMapPin,
  IconPlus,
  IconRouter,
  IconSearch,
} from "@tabler/icons-react";
import { useId, useRef, useState } from "react";
import {
  AgentUpdate,
  type Device,
  type Site,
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
  nameOf,
  Section,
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
  const online = approved.filter((d) => d.online).length;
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
      <Header
        title="Routers"
        about={
          approved.length > 0 &&
          (online === approved.length
            ? "Everything is online"
            : `${online} of ${approved.length} online`)
        }
      >
        {devices.length > 0 && add}
      </Header>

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
          <ul className="rows">
            {pending.map((device) => (
              <Pending
                key={device.id}
                device={device}
                act={act}
                onReject={() => setRejecting(device.id)}
              />
            ))}
          </ul>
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
                    <Chip key={f.label} value={f.label} size="sm">
                      {f.label} {count}
                    </Chip>
                  );
                })}
              </Group>
            </Chip.Group>
          </Stack>
          {shown.length > 0 ? (
            <SimpleGrid cols={{ base: 1, md: 2, xl: 3 }}>
              {shown.map((device) => (
                <RouterCard key={device.id} device={device} />
              ))}
            </SimpleGrid>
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

function Pending({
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
  const keyId = useId();
  return (
    <li style={{ flexWrap: "wrap" }}>
      <div className="row-main" style={{ flexBasis: 240 }}>
        <Text fw={550}>{name}</Text>
        <div className="row-facts">
          <span>{device.model || "Unknown model"}</span>
          <span>{device.site}</span>
          <Key id={keyId} value={device.fingerprint} />
        </div>
      </div>
      <Group className="edits" gap="xs">
        <Button
          variant="default"
          aria-label={`Reject ${name}`}
          aria-describedby={keyId}
          disabled={busy}
          onClick={onReject}
        >
          Reject
        </Button>
        <Button
          leftSection={<IconCheck size={18} />}
          aria-label={`Approve ${name}`}
          aria-describedby={keyId}
          loading={busy}
          onClick={() => run(() => act(() => api.approve(device.id)))}
        >
          Approve
        </Button>
      </Group>
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </li>
  );
}

export const OnlineBadge = ({ device }: { device: Device }) => (
  <Badge variant="dot" color={device.online ? "green" : "red"}>
    {device.online ? "Online" : "Offline"}
  </Badge>
);

function RouterCard({ device }: { device: Device }) {
  const { summary } = device;
  return (
    <Card
      component="a"
      href={`#routers/${device.id}`}
      className="link-card"
      aria-label={nameOf(device)}
    >
      <Stack gap="md" h="100%">
        <Group wrap="nowrap" align="flex-start" gap="sm">
          <ThemeIcon
            variant="light"
            size="xl"
            color={device.online ? "brand" : "gray"}
          >
            <IconRouter size={24} />
          </ThemeIcon>
          <div style={{ flex: 1, minWidth: 0 }}>
            <Title order={2} size="h5" lineClamp={1}>
              {nameOf(device)}
            </Title>
            <Text size="sm" c="dimmed" lineClamp={1}>
              {device.model || "Unknown model"}
            </Text>
          </div>
          <OnlineBadge device={device} />
        </Group>
        {summary ? (
          <>
            <SimpleGrid cols={2}>
              <Meter label="Processor" value={summary.cpu} />
              <Meter
                label="Memory"
                value={summary.memoryUsed / summary.memoryTotal}
              />
            </SimpleGrid>
            <Group justify="space-between" gap="xs">
              <Text size="sm" c="dimmed">
                {summary.wifiClients} Wi-Fi{" "}
                {summary.wifiClients === 1 ? "client" : "clients"}
              </Text>
              {summary.receivedPerSec !== undefined && (
                <Text size="sm" c="dimmed">
                  ↓ {bitRate(summary.receivedPerSec)}
                  {"  "}↑ {bitRate(summary.sentPerSec ?? 0)}
                </Text>
              )}
            </Group>
          </>
        ) : (
          <Text size="sm" c="dimmed">
            {device.online
              ? "Nothing was measured yet"
              : `Seen ${ago(device.secondsSinceSeen)}`}
          </Text>
        )}
        <Group gap="xs" mt="auto">
          <Badge color="gray" leftSection={<IconMapPin size={12} />}>
            {device.site}
          </Badge>
          <Badge color="gray">OpenWrt {device.openwrtRelease || "?"}</Badge>
          {device.vulnerable && <Vulnerable />}
          {device.agentUpdate !== AgentUpdate.MANUAL && (
            <ConfigBadge device={device} />
          )}
          <AgentBadge device={device} />
        </Group>
      </Stack>
    </Card>
  );
}

export const Vulnerable = () => (
  <Badge
    color="orange"
    leftSection={<IconAlertTriangle size={12} />}
    title="Security hole in the web interface, fixed in 25.12.7"
  >
    Update OpenWrt to 25.12.7
  </Badge>
);

/** Turns to a warning color when there is little left. */
export const strain = (value: number) =>
  value > 0.9 ? "red" : value > 0.75 ? "orange" : "brand";

function Meter({ label, value }: { label: string; value?: number }) {
  return (
    <div>
      <Group justify="space-between" mb={4}>
        <Text size="xs" c="dimmed">
          {label}
        </Text>
        <Text size="xs" fw={550}>
          {value === undefined ? "–" : percent(value)}
        </Text>
      </Group>
      <Progress
        aria-label={label}
        size="sm"
        value={(value ?? 0) * 100}
        color={strain(value ?? 0)}
      />
    </div>
  );
}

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
