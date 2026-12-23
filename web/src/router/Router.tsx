import {
  ActionIcon,
  Alert,
  Button,
  Group,
  Menu,
  Stack,
  Tabs,
  Text,
} from "@mantine/core";
import {
  IconArrowsDownUp,
  IconDatabaseImport,
  IconDevices,
  IconDotsVertical,
  IconGauge,
  IconGitCompare,
  IconHistory,
  IconNetwork,
  IconServerCog,
  IconShield,
  IconTopologyStar3,
  IconTrash,
  IconWifi,
} from "@tabler/icons-react";
import { useEffect, useRef, useState } from "react";
import {
  AgentUpdate,
  ConfigState,
  type Device,
  type DeviceDetail,
} from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import { AgentNotice } from "../Agent";
import { type Act, Loading } from "../App";
import * as api from "../api";
import { OnlineBadge, RemoveRouter, Vulnerable } from "../Devices";
import { ago } from "../format";
import { ConfigBadge, needsReview, Review } from "../Review";
import { ErrorNotice, Header, nameOf, useAction, useLoad } from "../ui";
import { Clients } from "./Clients";
import { Dhcp } from "./Dhcp";
import { Firewall } from "./Firewall";
import { History } from "./History";
import { Import } from "./Import";
import { Network } from "./Network";
import { Overview } from "./Overview";
import { System } from "./System";
import { Tailscale } from "./Tailscale";
import { Wifi } from "./Wifi";

const TABS = [
  { id: "overview", title: "Overview", icon: IconGauge, Tab: Overview },
  { id: "network", title: "Network", icon: IconNetwork, Tab: Network },
  { id: "wifi", title: "Wi-Fi", icon: IconWifi, Tab: Wifi },
  { id: "clients", title: "Clients", icon: IconDevices, Tab: Clients },
  { id: "firewall", title: "Firewall", icon: IconShield, Tab: Firewall },
  { id: "dhcp", title: "DHCP & DNS", icon: IconArrowsDownUp, Tab: Dhcp },
  {
    id: "tailscale",
    title: "Tailscale",
    icon: IconTopologyStar3,
    Tab: Tailscale,
  },
  { id: "system", title: "System", icon: IconServerCog, Tab: System },
  { id: "history", title: "History", icon: IconHistory, Tab: History },
] as const;

export function Router({
  device,
  tab,
  loadedAt,
  latest,
  act,
}: {
  device: Device;
  /** From the URL. There, "import" opens that dialog. */
  tab: string;
  /** When the device list was loaded. The details are loaded with it. */
  loadedAt?: Date;
  latest: string;
  act: Act;
}) {
  const { data, error } = useLoad(
    () => api.device(device.id),
    [device.id, loadedAt],
  );
  const [removing, setRemoving] = useState(false);
  const active = TABS.find((t) => t.id === tab) ?? TABS[0];
  const open = (id: string) => {
    location.hash = `#routers/${device.id}/${id}`;
  };
  const list = useRef<HTMLDivElement>(null);

  // On small screens, the tab may be out of sight.
  // biome-ignore lint/correctness/useExhaustiveDependencies: when it changes
  useEffect(() => {
    const element = list.current?.querySelector<HTMLElement>("[data-active]");
    const { offsetLeft = 0, offsetWidth = 0 } = element ?? {};
    const width = list.current?.clientWidth ?? 0;
    list.current?.scrollTo({ left: offsetLeft - (width - offsetWidth) / 2 });
  }, [active.id]);

  return (
    <>
      <Header
        back={{ href: "#routers", label: "Routers" }}
        title={nameOf(device)}
        about={
          <Group gap="xs" mt={4}>
            <OnlineBadge device={device} />
            {!device.online && <span>Seen {ago(device.secondsSinceSeen)}</span>}
            <Text
              component="a"
              size="sm"
              c="dimmed"
              href={`#sites/${device.siteId}`}
            >
              {device.site}
            </Text>
            <span>{device.model || "Unknown model"}</span>
            {device.vulnerable && <Vulnerable />}
          </Group>
        }
      >
        <Menu position="bottom-end" width={220} shadow="md">
          <Menu.Target>
            <ActionIcon
              className="edits"
              variant="default"
              size="lg"
              aria-label="More"
            >
              <IconDotsVertical size={18} />
            </ActionIcon>
          </Menu.Target>
          <Menu.Dropdown>
            <Menu.Item
              leftSection={<IconDatabaseImport size={16} />}
              disabled={!data?.fullControl}
              onClick={() => open("import")}
            >
              Import to the site
            </Menu.Item>
            <Menu.Item
              color="red"
              leftSection={<IconTrash size={16} />}
              onClick={() => setRemoving(true)}
            >
              Remove router
            </Menu.Item>
          </Menu.Dropdown>
        </Menu>
      </Header>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      <Pending device={device} act={act} />
      <AgentNotice device={device} latest={latest} act={act} />
      {data && !data.fullControl && (
        <Alert color="blue">
          {device.agentUpdate === AgentUpdate.UNSPECIFIED
            ? "Showing and changing everything needs a newer agent than the latest release."
            : "The agent of this router is too old to show and change everything. Update it first."}
        </Alert>
      )}
      {data?.fullControl && data.revisions.length === 0 && (
        <ImportOffer
          device={device}
          detail={data}
          onOpen={() => open("import")}
        />
      )}
      <Tabs
        value={active.id}
        onChange={(id) => id && open(id)}
        keepMounted={false}
      >
        <Tabs.List ref={list} className="scroll-tabs">
          {TABS.map(({ id, title, icon: Icon }) => (
            <Tabs.Tab key={id} value={id} leftSection={<Icon size={18} />}>
              {title}
            </Tabs.Tab>
          ))}
        </Tabs.List>
        <Tabs.Panel value={active.id} pt="lg">
          {data ? (
            <Stack gap="lg">
              <active.Tab
                device={device}
                detail={data}
                act={act}
                loadedAt={loadedAt}
              />
            </Stack>
          ) : (
            !error && <Loading />
          )}
        </Tabs.Panel>
      </Tabs>
      {tab === "import" && (
        <Import device={device} act={act} onClose={() => open("overview")} />
      )}
      {removing && (
        <RemoveRouter
          device={device}
          act={act}
          onClose={() => setRemoving(false)}
        />
      )}
    </>
  );
}

const EXPLANATIONS: Record<ConfigState, string> = {
  [ConfigState.UNSPECIFIED]: "",
  [ConfigState.CHANGED]:
    "This router differs from its settings. Nothing changes until you apply them.",
  [ConfigState.QUEUED]:
    "It starts once this router is online and the first router of the group works.",
  [ConfigState.SENT]:
    "The router tests the new config and goes back if it loses contact.",
  [ConfigState.FAILED]: "The router kept its old config.",
  [ConfigState.BLOCKED]: "",
};
const COLORS: Partial<Record<ConfigState, string>> = {
  [ConfigState.FAILED]: "red",
  [ConfigState.BLOCKED]: "red",
  [ConfigState.QUEUED]: "blue",
  [ConfigState.SENT]: "blue",
};

/** What was not applied yet. */
function Pending({ device, act }: { device: Device; act: Act }) {
  const [reviewing, setReviewing] = useState(false);
  const { busy, error, run } = useAction();
  const { config } = device;
  const toReview = needsReview(device);
  // Without its agent, nothing else works.
  const isShown =
    device.agentUpdate !== AgentUpdate.MANUAL &&
    (toReview || config !== ConfigState.UNSPECIFIED);
  return (
    <>
      {isShown && (
        <Alert
          color={COLORS[config] ?? "orange"}
          icon={<IconGitCompare size={20} />}
          title={<ConfigBadge device={device} />}
        >
          <Group justify="space-between" gap="sm">
            <Text size="sm" flex="1 1 240px">
              {device.configMessage ||
                (device.localChanges > 0
                  ? "Managed settings were edited on the router."
                  : EXPLANATIONS[config])}
            </Text>
            {[ConfigState.QUEUED, ConfigState.SENT].includes(config) && (
              <Button
                className="edits"
                variant="default"
                loading={busy}
                onClick={() => run(() => act(() => api.cancel(device.id)))}
              >
                Cancel
              </Button>
            )}
            {toReview && config !== ConfigState.BLOCKED && (
              <Button className="edits" onClick={() => setReviewing(true)}>
                Review changes
              </Button>
            )}
          </Group>
        </Alert>
      )}
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {reviewing && (
        <Review
          site={device.siteId}
          only={device.id}
          act={act}
          onClose={() => setReviewing(false)}
        />
      )}
    </>
  );
}

/** For new routers that were already set up by hand. */
function ImportOffer({
  device,
  detail,
  onOpen,
}: {
  device: Device;
  detail: DeviceDetail;
  onOpen: () => void;
}) {
  const { data } = useLoad(
    () => api.importable(device.id),
    // Until its first report, there is nothing to import.
    [device.id, detail.report?.config.length, detail.settings?.edits.length],
  );
  const count = data?.items.filter((i) => !i.problem).length ?? 0;
  if (count === 0) return null;
  return (
    <Alert
      className="edits"
      color="brand"
      icon={<IconDatabaseImport size={20} />}
      title="This router already has a config"
    >
      <Group justify="space-between" gap="sm">
        <Text size="sm" flex="1 1 240px">
          Bring its Wi-Fi, networks and fixed addresses to {device.site}, so
          that all routers there share them.
        </Text>
        <Button onClick={onOpen}>Choose what to import</Button>
      </Group>
    </Alert>
  );
}
