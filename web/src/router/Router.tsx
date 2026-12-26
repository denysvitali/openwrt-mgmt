import {
  ActionIcon,
  Alert,
  Anchor,
  Button,
  Card,
  EmptyState,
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
  IconDownload,
  IconExternalLink,
  IconEye,
  IconFileText,
  IconGauge,
  IconGitCompare,
  IconHistory,
  IconKey,
  IconMapPin,
  IconNetwork,
  IconReplace,
  IconRotate,
  IconServer2,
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
  type Site,
} from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import { AgentNotice } from "../Agent";
import { type Act, Loading } from "../App";
import { News } from "../announce";
import * as api from "../api";
import {
  ChannelOverlap,
  Exposed,
  isExposed,
  OnlineStatus,
  RemoveRouter,
  RouterIcon,
  SilentWifi,
  Vulnerable,
} from "../Devices";
import { OpenwrtNotice } from "../Openwrt";
import { configText, isOnlyMonitored } from "../Review";
import { Undecided, waitsForClients } from "../Rollout";
import { ErrorNotice, FormDialog, nameOf, useAction, useLoad } from "../ui";
import { replaceView } from "../view";
import { Clients } from "./Clients";
import { luciLinks } from "./config";
import { Dhcp } from "./Dhcp";
import { Firewall } from "./Firewall";
import { History } from "./History";
import { Import } from "./Import";
import { Log } from "./Log";
import { Network } from "./Network";
import { Overview } from "./Overview";
import { Move, Replace, ReplaceOffer } from "./Place";
import { Switches } from "./Switches";
import { System } from "./System";
import { Tailscale } from "./Tailscale";
import { Wifi } from "./Wifi";
import { WireGuard } from "./WireGuard";

const TABS = [
  { id: "overview", title: "Overview", icon: IconGauge, Tab: Overview },
  { id: "network", title: "Network", icon: IconNetwork, Tab: Network },
  { id: "wifi", title: "Wi-Fi", icon: IconWifi, Tab: Wifi },
  { id: "clients", title: "Clients", icon: IconDevices, Tab: Clients },
  { id: "switches", title: "Switches", icon: IconServer2, Tab: Switches },
  { id: "firewall", title: "Firewall", icon: IconShield, Tab: Firewall },
  { id: "dhcp", title: "DHCP & DNS", icon: IconArrowsDownUp, Tab: Dhcp },
  {
    id: "tailscale",
    title: "Tailscale",
    icon: IconTopologyStar3,
    Tab: Tailscale,
  },
  { id: "wireguard", title: "WireGuard", icon: IconKey, Tab: WireGuard },
  { id: "system", title: "System", icon: IconServerCog, Tab: System },
  { id: "history", title: "History", icon: IconHistory, Tab: History },
] as const;
export const partOfRouter = (id: string) =>
  TABS.find((t) => t.id === id)?.title;
/** What routers with an old agent report too. */
const BASICS = ["overview", "wifi", "clients", "history"];

export function Router({
  device,
  devices,
  sites,
  tab,
  loadedAt,
  act,
}: {
  device: Device;
  devices: Device[];
  sites: Site[];
  /** From the URL. A link to "import" opens that dialog. */
  tab: string;
  /** When the device list was loaded. The details are loaded with it. */
  loadedAt?: Date;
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
  const [importing, setImporting] = useState(false);
  const [placing, setPlacing] = useState<"replace" | "move">();
  const [showingLog, setShowingLog] = useState(false);
  const [restarting, setRestarting] = useState(false);
  const active = TABS.find((t) => t.id === tab) ?? TABS[0];
  const open = (id: string) => {
    location.hash = `#routers/${device.id}/${id}`;
  };
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (tab !== "import") return;
    setImporting(true);
    // Or the way back would lead to the dialog again.
    replaceView(`#routers/${device.id}`);
  }, [tab, device.id]);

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
      <div className="router-id">
        <span className="router-icon" data-online={device.online}>
          <RouterIcon device={device} size={26} />
        </span>
        <div className="router-name">
          <Title order={1} size="xl" lineClamp={2}>
            {nameOf(device)}
          </Title>
          <Text size="sm" c="dimmed">
            {device.model || "Unknown model"} at{" "}
            <Anchor href={`#sites/${device.siteId}`} inherit underline="always">
              {device.site}
            </Anchor>
          </Text>
          <Group gap="2px var(--mantine-spacing-md)" mt={4}>
            <OnlineStatus device={device} />
            {isExposed(device) && (
              <Anchor href={`#routers/${device.id}/firewall`}>
                <Exposed device={device} />
              </Anchor>
            )}
            {device.silentWifi.length > 0 && (
              <Anchor href={`#routers/${device.id}/wifi`}>
                <SilentWifi device={device} />
              </Anchor>
            )}
            {device.channelOverlap && (
              <Anchor href={`#routers/${device.id}/wifi`}>
                <ChannelOverlap device={device} />
              </Anchor>
            )}
            {device.vulnerable && (
              <Vulnerable>
                Security hole in OpenWrt {device.openwrtRelease}
              </Vulnerable>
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
            {/* Straight to the router: its pages are as powerful as root. */}
            {device.online &&
              data &&
              luciLinks(data).map(({ where, ip, url }) => (
                <Menu.Item
                  key={where}
                  component="a"
                  href={url}
                  target="_blank"
                  rel="noreferrer"
                  leftSection={<IconExternalLink size={16} />}
                >
                  Open LuCI in the {where}
                  <Text size="xs" c="dimmed">
                    {ip}
                  </Text>
                </Menu.Item>
              ))}
            <Menu.Item
              leftSection={<IconDatabaseImport size={16} />}
              disabled={!data?.fullControl}
              onClick={() => setImporting(true)}
            >
              Import to the site
            </Menu.Item>
            <Menu.Item
              leftSection={<IconReplace size={16} />}
              disabled={
                !device.online || !data?.fullControl || isOnlyMonitored(device)
              }
              onClick={() => setPlacing("replace")}
            >
              Replace a broken router
            </Menu.Item>
            <Menu.Item
              leftSection={<IconMapPin size={16} />}
              disabled={!sites.some((s) => s.id !== device.siteId)}
              onClick={() => setPlacing("move")}
            >
              Move to another site
            </Menu.Item>
            <Menu.Item
              leftSection={<IconFileText size={16} />}
              disabled={!device.online}
              onClick={() => setShowingLog(true)}
            >
              System log
            </Menu.Item>
            <Menu.Item
              leftSection={<IconRotate size={16} />}
              disabled={!device.online || isOnlyMonitored(device)}
              onClick={() => setRestarting(true)}
            >
              Restart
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
      <Tabs
        className="router"
        value={active.id}
        onChange={(id) => id && open(id)}
        // Each part loads something and is a step for the back button.
        activateTabWithKeyboard={false}
        keepMounted={false}
        orientation={wide ? "vertical" : "horizontal"}
      >
        <div className="router-parts">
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
        </div>
        <Tabs.Panel value={active.id}>
          <Stack gap="md">
            {error && <ErrorNotice>{error}</ErrorNotice>}

            <Progress
              device={device}
              // There, the choice is right below.
              unclear={
                active.id !== "network" && data?.networks.some((n) => n.problem)
              }
              onLog={() => setShowingLog(true)}
              act={act}
            />
            {device.rollout && (
              <Undecided device={device} devices={devices} act={act} />
            )}
            {!waitsForClients(device) && <Returned device={device} />}
            <AgentNotice device={device} act={act} />
            <OpenwrtNotice device={device} />
            {active.id === "overview" &&
              data?.fullControl &&
              device.online &&
              !isOnlyMonitored(device) &&
              data.revisions.length === 0 && (
                <ReplaceOffer
                  device={device}
                  devices={devices}
                  onOpen={() => setPlacing("replace")}
                />
              )}
            {active.id === "overview" &&
              data?.fullControl &&
              data.revisions.length === 0 && (
                <ImportOffer
                  device={device}
                  detail={data}
                  onOpen={() => setImporting(true)}
                />
              )}
            {data && !data.fullControl && !BASICS.includes(active.id) ? (
              <Card>
                <EmptyState
                  icon={<IconDownload />}
                  title="This needs a newer agent"
                  description={
                    device.agentUpdate === AgentUpdate.UNSPECIFIED
                      ? "The next release of the agent tells more about this router, and can change it."
                      : "Update the agent of this router to see this part of it, and to change it from here."
                  }
                />
              </Card>
            ) : data ? (
              <active.Tab
                device={device}
                devices={devices}
                detail={data}
                act={act}
                loadedAt={loadedAt}
              />
            ) : (
              !error && <Loading />
            )}
          </Stack>
        </Tabs.Panel>
      </Tabs>
      {importing && data && (
        <Import
          device={device}
          detail={data}
          act={act}
          onClose={() => setImporting(false)}
        />
      )}
      {placing === "replace" && (
        <Replace
          device={device}
          devices={devices}
          act={act}
          onClose={() => setPlacing(undefined)}
        />
      )}
      {placing === "move" && (
        <Move
          device={device}
          sites={sites}
          act={act}
          onClose={() => setPlacing(undefined)}
        />
      )}
      {showingLog && (
        <Log device={device} onClose={() => setShowingLog(false)} />
      )}
      {restarting && (
        <FormDialog
          title="Restart router?"
          save="Restart"
          danger
          act={act}
          action={() => api.restart(device.id)}
          onClose={() => setRestarting(false)}
          onSaved={() => setRestarting(false)}
        >
          <Text>
            Everyone who uses {nameOf(device)} is offline for a few minutes. It
            keeps its config, and is shown as online again once it is back.
          </Text>
        </FormDialog>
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
    "It starts once this router is online and not updating its agent, and the first router of the group works.",
  [ConfigState.SENT]:
    "The router tests the new config and goes back if it loses contact.",
  [ConfigState.FAILED]: "The router kept its old config.",
};
const COLORS: Partial<Record<ConfigState, string>> = {
  [ConfigState.FAILED]: "red",
  [ConfigState.BLOCKED]: "red",
  [ConfigState.QUEUED]: "blue",
  [ConfigState.SENT]: "blue",
  [ConfigState.ONLY_MONITORED]: "gray",
};

function Progress({
  device,
  unclear,
  onLog,
  act,
}: {
  device: Device;
  /** An admin has to choose what its networks are for. */
  unclear?: boolean;
  onLog: () => void;
  act: Act;
}) {
  const { busy, error, run } = useAction();
  const { config } = device;
  const color = COLORS[config];
  // Without its agent, nothing else works.
  if (!color || device.agentUpdate === AgentUpdate.MANUAL) return null;
  return (
    <Alert
      color={color}
      // Gray would be lost on the page.
      variant={isOnlyMonitored(device) ? "default" : undefined}
      icon={
        isOnlyMonitored(device) ? (
          <IconEye size={20} />
        ) : (
          <IconGitCompare size={20} />
        )
      }
      title={<News text={configText(device) ?? ""} />}
    >
      <Group justify="space-between" gap="sm">
        <Text size="sm" flex="1 1 240px">
          {device.configMessage || EXPLANATIONS[config]}
          {isOnlyMonitored(device) &&
            ` It does not get the settings of ${device.site}, such as Wi-Fi.`}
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
        {config === ConfigState.FAILED && device.online && (
          <Button className="edits" variant="default" onClick={onLog}>
            System log
          </Button>
        )}
        {config === ConfigState.BLOCKED && unclear && (
          <Button component="a" href={`#routers/${device.id}/network`}>
            Choose its networks
          </Button>
        )}
      </Group>
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </Alert>
  );
}

const count = (devices: number) =>
  `${devices} ${devices === 1 ? "device" : "devices"}`;

/**
 * A router goes back to its old config if it loses contact, but it cannot tell
 * if the new one locks out everyone on its Wi-Fi.
 */
function Returned({ device: { id, returnedClients } }: { device: Device }) {
  const { before = 0, back = 0, seconds = 0 } = returnedClients ?? {};
  if (before === 0) return null;
  const minutes = seconds / 60;
  const icon = <IconDevices size={20} />;
  if (back === before)
    return (
      minutes < 10 && (
        <Alert color="green" icon={icon}>
          Everything that was on the Wi-Fi before the change is back (
          {count(before)}).
        </Alert>
      )
    );
  if (minutes < 5)
    return (
      <Alert color="blue" icon={icon}>
        {back} of {count(before)} came back to the Wi-Fi after the change. This
        takes a few minutes.
      </Alert>
    );
  // Some always leave. After a while, that says nothing anymore.
  if (back > 0 && minutes > 60) return null;
  return (
    <Alert
      color={back === 0 ? "orange" : "gray"}
      icon={icon}
      title={
        back === 0
          ? "Nothing came back to the Wi-Fi after the change"
          : `${count(before - back)} of ${before} did not come back to the Wi-Fi`
      }
    >
      <Group justify="space-between" gap="sm">
        <Text size="sm" flex="1 1 240px">
          {back === 0
            ? `Before, it had ${count(before)}. Maybe they need another password or a network that works. If you do not find out why, go back to the config from before.`
            : "Maybe they left on their own. If not, they may need another password."}
        </Text>
        <Group gap="xs">
          <Button component="a" href="#clients" variant="default">
            Show clients
          </Button>
          {back === 0 && (
            <Button component="a" href={`#routers/${id}/history`}>
              Open history
            </Button>
          )}
        </Group>
      </Group>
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
          Move its Wi-Fi and fixed addresses to {device.site}, so that all
          routers there share them. Its networks stay as they are.
        </Text>
        <Button onClick={onOpen}>Choose what to import</Button>
      </Group>
    </Alert>
  );
}
