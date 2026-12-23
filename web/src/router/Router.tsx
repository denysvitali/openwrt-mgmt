import {
  ActionIcon,
  Alert,
  Button,
  Group,
  Menu,
  Stack,
  Tabs,
  Text,
  Title,
} from "@mantine/core";
import { useMediaQuery } from "@mantine/hooks";
import {
  IconArrowsDownUp,
  IconDatabaseImport,
  IconDevices,
  IconDotsVertical,
  IconGauge,
  IconGitCompare,
  IconHistory,
  IconNetwork,
  IconRouter,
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
import { OnlineStatus, RemoveRouter, Vulnerable } from "../Devices";
import { ConfigBadge, needsReview, Review } from "../Review";
import { ChangeBar, ErrorNotice, nameOf, useAction, useLoad } from "../ui";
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
  const wide = useMediaQuery("(min-width: 62em)", undefined, {
    getInitialValueInEffect: false,
  });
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
  }, [active.id, wide]);

  return (
    <>
      <Tabs
        className="router"
        value={active.id}
        onChange={(id) => id && open(id)}
        keepMounted={false}
        orientation={wide ? "vertical" : "horizontal"}
      >
        <aside>
          <div className="router-id">
            <span className="router-icon" data-online={device.online}>
              <IconRouter size={26} stroke={1.5} />
            </span>
            <div className="router-name">
              <Title order={1} size="lg" lineClamp={2}>
                {nameOf(device)}
              </Title>
              <Text size="xs" c="dimmed" lineClamp={1}>
                {device.model || "Unknown model"}
              </Text>
              <Group gap="xs">
                <OnlineStatus device={device} />
                {device.vulnerable && (
                  <Vulnerable>{device.openwrtRelease}</Vulnerable>
                )}
              </Group>
            </div>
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
          </div>
          <Tabs.List
            ref={list}
            className={wide ? "side-tabs" : "scroll-tabs"}
            aria-label={`Parts of ${nameOf(device)}`}
          >
            {TABS.map(({ id, title, icon: Icon }) => (
              <Tabs.Tab
                key={id}
                value={id}
                leftSection={<Icon size={18} stroke={1.6} />}
              >
                {title}
              </Tabs.Tab>
            ))}
          </Tabs.List>
        </aside>
        <Tabs.Panel value={active.id}>
          <Stack gap="md">
            {error && <ErrorNotice>{error}</ErrorNotice>}

            <Progress device={device} act={act} />
            <AgentNotice device={device} latest={latest} act={act} />
            {data && !data.fullControl && (
              <Alert color="blue">
                {device.agentUpdate === AgentUpdate.UNSPECIFIED
                  ? "Showing and changing everything needs a newer agent than the latest release."
                  : "The agent of this router is too old to show and change everything. Update it first."}
              </Alert>
            )}
            {active.id === "overview" &&
              data?.fullControl &&
              data.revisions.length === 0 && (
                <ImportOffer
                  device={device}
                  detail={data}
                  onOpen={() => open("import")}
                />
              )}
            {data ? (
              <active.Tab
                device={device}
                detail={data}
                act={act}
                loadedAt={loadedAt}
              />
            ) : (
              !error && <Loading />
            )}
            <Changes device={device} act={act} />
          </Stack>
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

const EXPLANATIONS: Partial<Record<ConfigState, string>> = {
  [ConfigState.QUEUED]:
    "It starts once this router is online and the first router of the group works.",
  [ConfigState.SENT]:
    "The router tests the new config and goes back if it loses contact.",
  [ConfigState.FAILED]: "The router kept its old config.",
};
const COLORS: Partial<Record<ConfigState, string>> = {
  [ConfigState.FAILED]: "red",
  [ConfigState.BLOCKED]: "red",
  [ConfigState.QUEUED]: "blue",
  [ConfigState.SENT]: "blue",
};

/** What was not applied yet, or did not work. */
function Changes({ device, act }: { device: Device; act: Act }) {
  const [reviewing, setReviewing] = useState(false);
  if (device.agentUpdate === AgentUpdate.MANUAL) return null;
  return (
    <>
      {needsReview(device) && device.config !== ConfigState.BLOCKED && (
        <ChangeBar
          text={
            device.localChanges > 0
              ? "Managed settings were edited on the router"
              : "There are changes to apply"
          }
          onReview={() => setReviewing(true)}
        />
      )}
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

function Progress({ device, act }: { device: Device; act: Act }) {
  const { busy, error, run } = useAction();
  const { config } = device;
  const color = COLORS[config];
  // Without its agent, nothing else works.
  if (!color || device.agentUpdate === AgentUpdate.MANUAL) return null;
  return (
    <Alert
      color={color}
      icon={<IconGitCompare size={20} />}
      title={<ConfigBadge device={device} />}
    >
      <Group justify="space-between" gap="sm">
        <Text size="sm" flex="1 1 240px">
          {device.configMessage || EXPLANATIONS[config]}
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
      </Group>
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </Alert>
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
