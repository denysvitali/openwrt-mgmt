import { create } from "@bufbuild/protobuf";
import {
  Alert,
  Button,
  Card,
  Code,
  EmptyState,
  NumberInput,
  SegmentedControl,
  Stack,
  Switch,
  TagsInput,
  Text,
  TextInput,
} from "@mantine/core";
import {
  IconAlertTriangle,
  IconDeviceMobile,
  IconInfoCircle,
  IconKey,
  IconPencil,
  IconPlus,
  IconRouter,
} from "@tabler/icons-react";
import { useState } from "react";
import type { WireGuardPeerStatus } from "../../gen/openwrt_mgmt/agent/v1/agent_pb";
import {
  type WireGuard as Wanted,
  type WireGuardPeer,
  WireGuardPeerSchema,
  WireGuardSchema,
} from "../../gen/openwrt_mgmt/settings/v1/settings_pb";
import { bytes, duration } from "../format";
import { qr } from "../qr";
import {
  Actions,
  Dialog,
  Facts,
  FormDialog,
  List,
  Section,
  Status,
} from "../ui";
import { save, type TabProps } from "./Edit";
import { Software } from "./Shaping";
import { lanNetwork } from "./Tailscale";

/** A device that is there says so at least this often, in seconds. */
const SILENCE = 180;

const isPrivate = (address: string) =>
  /^(10|127|169\.254|192\.168|172\.(1[6-9]|2\d|3[01])|100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7]))\./.test(
    address,
  );

/** The IPv4 address towards the internet. */
const uplinkAddress = ({ detail }: TabProps) =>
  detail.report?.interfaces
    .find((i) => i.gateways.some((g) => g.includes(".")))
    ?.addresses.find((a) => a.includes("."))
    ?.split("/")[0];

/** The first three numbers of the addresses in the tunnel. */
const prefixOf = (wanted: Wanted) =>
  wanted.address.split(".").slice(0, 3).join(".");

const change = ({ device }: TabProps, change: (wanted: Wanted) => Wanted) =>
  save(device.id, (s) => {
    if (!s.wireguard) throw new Error("Someone else turned WireGuard off");
    return { ...s, wireguard: change(s.wireguard) };
  });

export function WireGuard(props: TabProps) {
  const { device, detail } = props;
  const [editing, setEditing] = useState(false);
  const [adding, setAdding] = useState(false);
  const [peer, setPeer] = useState<WireGuardPeer>();
  const [config, setConfig] = useState<{ name: string; text: string }>();
  const wanted = detail.settings?.wireguard;
  const status = detail.report?.wireguard;
  const uplink = uplinkAddress(props);
  const now = Number(detail.report?.system?.time ?? 0);
  const of = (peer: WireGuardPeer) =>
    status?.peers.find((p) => p.publicKey === peer.publicKey);
  const edit = (
    <Button
      className="edits"
      variant={wanted ? "light" : "filled"}
      leftSection={wanted && <IconPencil size={18} />}
      style={{ flexShrink: 0 }}
      disabled={!detail.canInstall}
      onClick={() => setEditing(true)}
    >
      {wanted ? "Edit" : "Set up WireGuard"}
    </Button>
  );
  const isAccessPoint = detail.settings?.accessPoint ?? false;

  return (
    <>
      {!wanted ? (
        <Card>
          <EmptyState
            icon={<IconKey />}
            title="Connect from outside with WireGuard"
            description={
              isAccessPoint
                ? "This belongs on the gateway of the site."
                : detail.canInstall
                  ? "For single phones, computers and routers. It opens a port to the internet, so it only works if the router has a public address. Without one, use Tailscale."
                  : "Update the agent of this router to set up WireGuard from here."
            }
          >
            {!isAccessPoint && <EmptyState.Actions>{edit}</EmptyState.Actions>}
          </EmptyState>
        </Card>
      ) : (
        <>
          <Section title="WireGuard" action={edit}>
            <Software {...props} />
            {uplink && isPrivate(uplink) && (
              <Alert color="orange" icon={<IconAlertTriangle size={20} />}>
                Another router is in front of this one, or the provider shares
                its address among customers. Forward UDP port {wanted.port} to{" "}
                {uplink} there. If that is not possible, use Tailscale.
              </Alert>
            )}
            <Facts
              cols={{ base: 1, sm: 2 }}
              facts={[
                [
                  "Others find it at",
                  wanted.endpoint && `${wanted.endpoint}, port ${wanted.port}`,
                ],
                ["Address in the tunnel", wanted.address],
                [
                  "Others reach",
                  [
                    "the router",
                    wanted.reachesLan && "the LAN",
                    wanted.reachesInternet && "the internet",
                  ]
                    .filter((what) => what)
                    .join(", "),
                ],
                [
                  "Public key",
                  status?.publicKey ? (
                    <Code key="key">{status.publicKey}</Code>
                  ) : (
                    "The router makes it when this is applied"
                  ),
                ],
              ]}
            />
          </Section>
          <Section
            title="Devices"
            about={
              status?.publicKey
                ? "Each has a tunnel to the router. They cannot reach each other."
                : "Review and apply WireGuard first. After that, the router has a key that phones need, and you can add them."
            }
            action={
              status?.publicKey && (
                <Button
                  className="edits"
                  variant="light"
                  style={{ flexShrink: 0 }}
                  leftSection={<IconPlus size={18} />}
                  onClick={() => setAdding(true)}
                >
                  Add
                </Button>
              )
            }
          >
            <List
              items={wanted.peers}
              id={(p) => p.publicKey}
              title="Name"
              name={(p) => p.name}
              icon={(p) =>
                p.networks.length || p.endpoint ? (
                  <IconRouter size={18} />
                ) : (
                  <IconDeviceMobile size={18} />
                )
              }
              columns={[
                {
                  title: "Status",
                  cell: (p) =>
                    device.online && <PeerStatus status={of(p)} now={now} />,
                },
                { title: "Address", cell: (p) => p.address },
                { title: "Networks", cell: (p) => p.networks.join(", ") },
                {
                  title: "Traffic",
                  cell: (p) => {
                    const { rxBytes = 0n, txBytes = 0n } = of(p) ?? {};
                    const all = Number(rxBytes + txBytes);
                    return all > 0 && bytes(all);
                  },
                },
              ]}
              onOpen={(p) => () => setPeer(p)}
            />
          </Section>
        </>
      )}
      {editing && <TunnelForm {...props} onClose={() => setEditing(false)} />}
      {(adding || peer) && (
        <PeerForm
          {...props}
          peer={peer}
          onConfig={setConfig}
          onClose={() => {
            setAdding(false);
            setPeer(undefined);
          }}
        />
      )}
      {config && (
        <PhoneConfig {...config} onClose={() => setConfig(undefined)} />
      )}
    </>
  );
}

function PeerStatus({
  status,
  now,
}: {
  status?: WireGuardPeerStatus;
  now: number;
}) {
  if (!status) return <Status color="gray">Not applied yet</Status>;
  if (!status.lastHandshake) return <Status color="gray">Never seen</Status>;
  const ago = Math.max(0, now - Number(status.lastHandshake));
  return ago < SILENCE ? (
    <Status color="green">Connected</Status>
  ) : (
    <Status color="gray">Seen {duration(ago)} ago</Status>
  );
}

function TunnelForm(props: TabProps & { onClose: () => void }) {
  const { device, detail, act, onClose } = props;
  const old = detail.settings?.wireguard;
  const [draft, setDraft] = useState<Wanted>(() => {
    if (old) return old;
    const uplink = uplinkAddress(props) ?? "";
    // So that a phone can have tunnels to several routers.
    const [a = 0, b = 0] = crypto.getRandomValues(new Uint8Array(2));
    return create(WireGuardSchema, {
      address: `10.${128 + (a % 127)}.${b}.1/24`,
      port: 51820,
      endpoint: isPrivate(uplink) ? "" : uplink,
      reachesLan: true,
      reachesInternet: true,
    });
  });
  const set = (change: Partial<Wanted>) => setDraft({ ...draft, ...change });
  return (
    <FormDialog
      title={old ? "WireGuard" : "Set up WireGuard"}
      act={act}
      action={() =>
        save(device.id, (s) => ({
          ...s,
          // Someone may have added a device meanwhile.
          wireguard: { ...draft, peers: s.wireguard?.peers ?? [] },
        }))
      }
      onClose={onClose}
      onSaved={onClose}
      remove={
        old && {
          label: "Turn it off",
          action: () =>
            save(device.id, (s) => ({ ...s, wireguard: undefined })),
        }
      }
    >
      <TextInput
        label="Public name or address"
        description="Where phones find this router. An address may change, so a name is better, such as one from a dynamic DNS service."
        placeholder="home.example.com"
        required
        value={draft.endpoint}
        onChange={(e) => set({ endpoint: e.target.value.trim() })}
      />
      <NumberInput
        label="UDP port"
        required
        min={1}
        max={65535}
        allowDecimal={false}
        hideControls
        value={draft.port || ""}
        onChange={(port) => set({ port: Number(port) })}
      />
      <TextInput
        label="Address of the router in the tunnel"
        description="In a network that is in use nowhere else"
        required
        value={draft.address}
        onChange={(e) => set({ address: e.target.value.trim() })}
      />
      <Switch
        labelPosition="left"
        label="Reach the LAN"
        checked={draft.reachesLan}
        onChange={(e) => set({ reachesLan: e.target.checked })}
      />
      <Switch
        labelPosition="left"
        label="Use the internet connection of the router"
        description="Phones then send everything through the tunnel."
        checked={draft.reachesInternet}
        onChange={(e) => set({ reachesInternet: e.target.checked })}
      />
      <Alert color="blue" icon={<IconInfoCircle size={20} />}>
        {old
          ? "Devices keep the config they have. After changing the port, the name or an address, add them again."
          : "If the router does not have WireGuard yet, it installs it when you apply this, and restarts once."}
      </Alert>
    </FormDialog>
  );
}

const base64 = (bytes: Uint8Array) => btoa(String.fromCharCode(...bytes));

/** What the browser makes for a phone. The server only gets the public key. */
async function makeKeys() {
  try {
    const keys = (await crypto.subtle.generateKey({ name: "X25519" }, true, [
      "deriveBits",
    ])) as CryptoKeyPair;
    const [secret, open] = await Promise.all([
      crypto.subtle.exportKey("pkcs8", keys.privateKey),
      crypto.subtle.exportKey("raw", keys.publicKey),
    ]);
    return {
      // It is at the end, after what says which kind of key it is.
      privateKey: base64(new Uint8Array(secret).slice(-32)),
      publicKey: base64(new Uint8Array(open)),
    };
  } catch {
    throw new Error(
      "This browser is too old to make a key. Update it, or use another one.",
    );
  }
}

function PeerForm({
  peer: old,
  onConfig,
  onClose,
  ...props
}: TabProps & {
  peer?: WireGuardPeer;
  onConfig: (config: { name: string; text: string }) => void;
  onClose: () => void;
}) {
  const { detail, act } = props;
  const wanted = detail.settings?.wireguard;
  const [isRouter, setIsRouter] = useState(
    !!old && (old.networks.length > 0 || old.endpoint !== ""),
  );
  const [draft, setDraft] = useState(old ?? create(WireGuardPeerSchema));
  const set = (change: Partial<WireGuardPeer>) =>
    setDraft({ ...draft, ...change });
  if (!wanted) return null;

  const store = (peer: WireGuardPeer) =>
    change(props, (w) => {
      const others = w.peers.filter((p) => p.publicKey !== old?.publicKey);
      const taken = new Set(others.map((p) => p.address));
      const all = Array.from(
        { length: 253 },
        (_, i) => `${prefixOf(w)}.${i + 2}`,
      );
      peer.address ||= all.find((a) => !taken.has(a)) ?? "";
      return {
        ...w,
        peers: old
          ? w.peers.map((p) => (p.publicKey === old.publicKey ? peer : p))
          : [...w.peers, peer],
      };
    });
  async function addPhone() {
    const { privateKey, publicKey } = await makeKeys();
    const peer = { ...draft, publicKey };
    await store(peer);
    onConfig({
      name: peer.name,
      text: phoneConfig(props, wanted as Wanted, peer, privateKey),
    });
  }

  return (
    <FormDialog
      title={old ? old.name : "Add a device"}
      save={old || isRouter ? "Save" : "Add and show its config"}
      act={act}
      action={() => (old || isRouter ? store({ ...draft }) : addPhone())}
      onClose={onClose}
      onSaved={onClose}
      remove={
        old && {
          action: () =>
            change(props, (w) => ({
              ...w,
              peers: w.peers.filter((p) => p.publicKey !== old.publicKey),
            })),
        }
      }
    >
      {!old && (
        <SegmentedControl
          aria-label="Kind of device"
          value={isRouter ? "router" : "phone"}
          onChange={(kind) => setIsRouter(kind === "router")}
          data={[
            { value: "phone", label: "Phone or computer" },
            { value: "router", label: "Another router" },
          ]}
        />
      )}
      <TextInput
        label="Name"
        required
        maxLength={32}
        value={draft.name}
        onChange={(e) => set({ name: e.target.value })}
      />
      {isRouter ? (
        <>
          <TextInput
            label="Its public key"
            required
            autoComplete="off"
            spellCheck={false}
            value={draft.publicKey}
            onChange={(e) => set({ publicKey: e.target.value.trim() })}
          />
          <TagsInput
            label="Networks behind it"
            description="Only private ones, such as 192.168.7.0/24"
            splitChars={[",", " "]}
            value={draft.networks}
            onChange={(networks) => set({ networks })}
          />
          <TextInput
            label="Its public name or address"
            description="Empty if it connects to this router by itself"
            value={draft.endpoint}
            onChange={(e) => {
              const endpoint = e.target.value.trim();
              set({ endpoint, endpointPort: draft.endpointPort || 51820 });
            }}
          />
          {draft.endpoint && (
            <NumberInput
              label="Its UDP port"
              required
              min={1}
              max={65535}
              allowDecimal={false}
              hideControls
              value={draft.endpointPort || ""}
              onChange={(port) => set({ endpointPort: Number(port) })}
            />
          )}
          <Alert color="blue" icon={<IconInfoCircle size={20} />}>
            The other router needs the public key of this one, its name and
            port, and the networks behind it.
          </Alert>
        </>
      ) : (
        <Alert color="blue" icon={<IconInfoCircle size={20} />}>
          {old
            ? "Its config was only shown once. If it is lost, remove the device and add it again."
            : "Its key is made in this browser, and shown only once in a QR code. The server never sees it."}
        </Alert>
      )}
    </FormDialog>
  );
}

function phoneConfig(
  props: TabProps,
  wanted: Wanted,
  peer: WireGuardPeer,
  privateKey: string,
) {
  const lan = wanted.reachesLan && lanNetwork(props);
  const networks = wanted.reachesInternet
    ? ["0.0.0.0/0", "::/0"]
    : [`${prefixOf(wanted)}.0/24`, ...(lan ? [lan] : [])];
  const { endpoint } = wanted;
  const host = endpoint.includes(":") ? `[${endpoint}]` : endpoint;
  return `[Interface]
PrivateKey = ${privateKey}
Address = ${peer.address}/32
DNS = ${wanted.address.split("/")[0]}

[Peer]
PublicKey = ${props.detail.report?.wireguard?.publicKey}
AllowedIPs = ${networks.join(", ")}
Endpoint = ${host}:${wanted.port}
PersistentKeepalive = 25
`;
}

function PhoneConfig({
  name,
  text,
  onClose,
}: {
  name: string;
  text: string;
  onClose: () => void;
}) {
  const [rows] = useState(() => qr(text));
  // With the empty edge that scanners need.
  const size = rows.length + 8;
  const path = rows
    .flatMap((row, y) =>
      row.map((dark, x) => (dark ? `M${x + 4} ${y + 4}h1v1h-1z` : "")),
    )
    .join("");
  const file = `${name.replace(/[^a-zA-Z0-9]+/g, "-").slice(0, 15) || "wg"}.conf`;
  return (
    <Dialog title={`Config for ${name}`} kind="side" onClose={onClose}>
      <Stack gap="md">
        <Text size="sm">
          Scan this in the WireGuard app. It is shown only once, and whoever has
          it can connect.
        </Text>
        <svg
          viewBox={`0 0 ${size} ${size}`}
          role="img"
          aria-label="QR code with the config"
          shapeRendering="crispEdges"
          style={{ width: "100%", maxWidth: 340, alignSelf: "center" }}
        >
          <rect width={size} height={size} fill="#fff" />
          <path d={path} fill="#000" />
        </svg>
        <Alert color="orange" icon={<IconAlertTriangle size={20} />}>
          It works once you have reviewed and applied this change.
        </Alert>
        <Actions>
          <Button
            variant="default"
            component="a"
            download={file}
            href={`data:application/octet-stream,${encodeURIComponent(text)}`}
          >
            Download for a computer
          </Button>
          <Button onClick={onClose}>Done</Button>
        </Actions>
      </Stack>
    </Dialog>
  );
}
