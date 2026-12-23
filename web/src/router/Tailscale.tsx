import { create } from "@bufbuild/protobuf";
import {
  Alert,
  Badge,
  Button,
  Card,
  EmptyState,
  Group,
  Code as Inline,
  List,
  Loader,
  PasswordInput,
  Stack,
  Switch,
  TagsInput,
  Text,
  TextInput,
} from "@mantine/core";
import {
  IconAlertTriangle,
  IconExternalLink,
  IconPencil,
  IconTopologyStar3,
} from "@tabler/icons-react";
import { useState } from "react";
import {
  TailscaleSchema,
  type TailscaleStatus,
  TailscaleStatusSchema,
  type Tailscale as Wanted,
} from "../../gen/openwrt_mgmt/agent/v1/agent_pb";
import { ErrorNotice, FormDialog, Row, Section, useAction } from "../ui";
import { entries, one } from "./config";
import { save, type TabProps } from "./Edit";

const STATES: Record<string, [string, string]> = {
  Running: ["green", "Connected"],
  NeedsLogin: ["orange", "Waits for a login"],
  NeedsMachineAuth: ["orange", "Waits for approval in the tailnet"],
  Starting: ["blue", "Starting"],
  Stopped: ["gray", "Turned off"],
};

export function Tailscale({ device, detail, act }: TabProps) {
  const [editing, setEditing] = useState(false);
  const wanted = detail.settings?.tailscale;
  const status = detail.report?.tailscale ?? create(TailscaleStatusSchema);
  const { busy, error, run } = useAction();
  const isRunning = status.state !== "";
  const edit = (
    <Button
      className="edits"
      variant={wanted ? "light" : "filled"}
      leftSection={wanted && <IconPencil size={18} />}
      style={{ flexShrink: 0 }}
      disabled={!detail.fullControl}
      onClick={() => setEditing(true)}
    >
      {wanted ? "Edit" : "Set up Tailscale"}
    </Button>
  );

  return (
    <>
      {status.failure && (
        <Alert
          color="red"
          icon={<IconAlertTriangle size={20} />}
          title="The last change did not work"
        >
          <Stack gap="sm" align="flex-start">
            {status.failure}
            {wanted && (
              <Button
                className="edits"
                size="xs"
                loading={busy}
                onClick={() =>
                  run(() =>
                    act(() =>
                      save(device.id, (s) => ({
                        ...s,
                        tailscale: s.tailscale && {
                          ...s.tailscale,
                          // Has to be applied like any other change.
                          attempt: s.tailscale.attempt + 1,
                        },
                      })),
                    ),
                  )
                }
              >
                Try again
              </Button>
            )}
          </Stack>
        </Alert>
      )}
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {status.progress && (
        <Alert color="blue" icon={<Loader size={18} />}>
          {status.progress}…
        </Alert>
      )}
      {status.state === "NeedsLogin" && !status.progress && (
        <Login status={status} />
      )}

      {!wanted && !isRunning ? (
        <Card>
          <EmptyState
            icon={<IconTopologyStar3 />}
            title="Reach this router from anywhere"
            description={
              detail.fullControl
                ? "Tailscale connects your devices over an encrypted private network, without opening ports. The router installs it by itself and needs about 24 MB of free storage."
                : "Update the agent of this router to set up Tailscale from here."
            }
          >
            <EmptyState.Actions>{edit}</EmptyState.Actions>
          </EmptyState>
        </Card>
      ) : (
        <Section
          title={
            <Group gap="xs">
              Tailscale
              <State status={status} />
            </Group>
          }
          about={
            wanted
              ? undefined
              : "It was set up on the router itself. If you set it up here, these settings replace its own."
          }
          action={edit}
        >
          <ul className="rows">
            {status.name && (
              <Row
                title={status.name}
                facts={
                  <>
                    <span>{status.tailnet}</span>
                    {status.addresses.map((address) => (
                      <Inline key={address}>{address}</Inline>
                    ))}
                  </>
                }
              />
            )}
            {wanted && (
              <Row
                title="Offers to the tailnet"
                facts={
                  <>
                    {wanted.advertiseRoutes.map((route) => (
                      <Inline key={route}>{route}</Inline>
                    ))}
                    {wanted.advertiseExitNode && <span>Exit node</span>}
                    {!wanted.advertiseRoutes.length &&
                      !wanted.advertiseExitNode && (
                        <span>Only the router itself</span>
                      )}
                  </>
                }
              />
            )}
            {status.version && (
              <Row title="Version" facts={<span>{status.version}</span>} />
            )}
          </ul>
          {status.problems.length > 0 && (
            <Alert color="orange" icon={<IconAlertTriangle size={20} />}>
              <List size="sm">
                {status.problems.map((problem) => (
                  <List.Item key={problem}>{problem}</List.Item>
                ))}
              </List>
            </Alert>
          )}
          {wanted &&
            (wanted.advertiseRoutes.length > 0 || wanted.advertiseExitNode) && (
              <Text size="sm" c="dimmed">
                Networks and exit nodes also have to be approved in the admin
                console of Tailscale.
              </Text>
            )}
        </Section>
      )}

      {status.peers.length > 0 && (
        <Section title="Other devices in the tailnet">
          <ul className="rows">
            {status.peers.map((peer) => (
              <Row
                key={peer.address + peer.name}
                title={peer.name}
                facts={
                  <>
                    <Badge variant="dot" color={peer.online ? "green" : "gray"}>
                      {peer.online ? "Online" : "Offline"}
                    </Badge>
                    <Inline>{peer.address}</Inline>
                    <span>{peer.os}</span>
                  </>
                }
              />
            ))}
          </ul>
        </Section>
      )}

      {editing && (
        <TailscaleForm
          device={device}
          detail={detail}
          act={act}
          onClose={() => setEditing(false)}
        />
      )}
    </>
  );
}

function State({ status }: { status: TailscaleStatus }) {
  const [color, label] = STATES[status.state] ?? [
    "gray",
    status.state || "Not running",
  ];
  return (
    <Badge variant="dot" color={color}>
      {label}
    </Badge>
  );
}

function Login({ status }: { status: TailscaleStatus }) {
  // The router says where to go, so only a real web page will do.
  const url = /^https:\/\//.test(status.authUrl) ? status.authUrl : undefined;
  return (
    <Alert
      color="orange"
      icon={<IconExternalLink size={20} />}
      title="Log in to add this router to your tailnet"
    >
      <Stack gap="sm" align="flex-start">
        {url ? (
          <>
            <span>
              This opens {new URL(url).host}. Whoever logs in there decides
              which tailnet the router joins.
            </span>
            <Button
              component="a"
              size="xs"
              href={url}
              target="_blank"
              rel="noreferrer"
            >
              Log in
            </Button>
          </>
        ) : (
          "The link shows up here in a moment, for those who may change this router."
        )}
      </Stack>
    </Alert>
  );
}

/** The LAN as others have to know it, for example 192.168.1.0/24. */
function lanNetwork({ detail }: TabProps) {
  const lan = entries(detail, "network", "interface").find(
    (e) => e.name === "lan",
  );
  const address = one(lan, "ipaddr").includes("/")
    ? one(lan, "ipaddr").split(" ")[0]
    : detail.report?.lanAddress;
  const [ip, size] = (address ?? "").split("/");
  const parts = (ip ?? "").split(".").map(Number);
  const prefix = Number(size);
  if (parts.length !== 4 || !size || prefix < 1 || prefix > 32) return "";
  const network = parts.map((part, i) => {
    const bits = Math.min(8, Math.max(0, prefix - 8 * i));
    return part & (256 - 2 ** (8 - bits));
  });
  return `${network.join(".")}/${prefix}`;
}

function TailscaleForm(props: TabProps & { onClose: () => void }) {
  const { device, detail, act, onClose } = props;
  const old = detail.settings?.tailscale;
  const lan = lanNetwork(props);
  const [draft, setDraft] = useState<Wanted>(
    old ?? create(TailscaleSchema, { advertiseRoutes: lan ? [lan] : [] }),
  );
  const set = (change: Partial<Wanted>) => setDraft({ ...draft, ...change });
  return (
    <FormDialog
      title={old ? "Tailscale" : "Set up Tailscale"}
      act={act}
      action={() => save(device.id, (s) => ({ ...s, tailscale: draft }))}
      onClose={onClose}
      onSaved={onClose}
      remove={
        old && {
          label: "Leave the tailnet",
          action: () =>
            save(device.id, (s) => ({ ...s, tailscale: undefined })),
        }
      }
    >
      <PasswordInput
        label="Auth key"
        description={
          old
            ? "Leave it empty to keep what was saved."
            : "Create one in the admin console of Tailscale. Without it, you get a link to log in after applying this."
        }
        placeholder={old ? "Unchanged" : "tskey-auth-…"}
        autoComplete="off"
        value={draft.authKey}
        onChange={(e) => set({ authKey: e.target.value.trim() })}
      />
      <TextInput
        label="Name in the tailnet"
        placeholder={device.hostname}
        maxLength={63}
        value={draft.hostname}
        onChange={(e) => set({ hostname: e.target.value })}
      />
      <TagsInput
        label="Networks to offer"
        description={
          lan
            ? `Others in the tailnet reach devices in them. Your LAN is ${lan}.`
            : "Others in the tailnet reach devices in them."
        }
        data={lan ? [lan] : []}
        splitChars={[",", " "]}
        value={draft.advertiseRoutes}
        onChange={(advertiseRoutes) => set({ advertiseRoutes })}
      />
      <Switch
        label="Offer to be an exit node"
        description="Others in the tailnet can use the internet connection of this router."
        checked={draft.advertiseExitNode}
        onChange={(e) => set({ advertiseExitNode: e.target.checked })}
      />
      <Switch
        label="Reach networks that others offer"
        description="Devices in your LAN can use them too."
        checked={draft.acceptRoutes}
        onChange={(e) => set({ acceptRoutes: e.target.checked })}
      />
      <TextInput
        label="Control server"
        description="Only if you run your own, such as Headscale."
        placeholder="https://controlplane.tailscale.com"
        type="url"
        value={draft.loginServer}
        onChange={(e) => set({ loginServer: e.target.value.trim() })}
      />
    </FormDialog>
  );
}
