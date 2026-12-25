import { create } from "@bufbuild/protobuf";
import {
  Alert,
  List as Bullets,
  Button,
  Card,
  EmptyState,
  Group,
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
import { useContext, useState } from "react";
import {
  TailscaleSchema,
  type TailscaleStatus,
  TailscaleStatusSchema,
  type Tailscale as Wanted,
} from "../../gen/openwrt_mgmt/agent/v1/agent_pb";
import { News } from "../announce";
import {
  Access,
  ErrorNotice,
  Facts,
  FormDialog,
  List,
  Section,
  Status,
  useAction,
} from "../ui";
import { entries, lanOf, one } from "./config";
import { FieldGroup, Rare, save, type TabProps } from "./Edit";

const STATES: Record<string, [string, string]> = {
  Running: ["green", "Connected"],
  NeedsLogin: ["orange", "Waits for a login"],
  NeedsMachineAuth: ["orange", "Waits for approval in the tailnet"],
  Starting: ["blue", "Starting"],
  NoState: ["blue", "Starting"],
  Stopped: ["gray", "Turned off"],
};

const NOT_THEIRS =
  "Only people with access to the whole organization can change this.";
const NO_ROOM = "No room for Tailscale";

/** Only who sees all sites decides what they share, see `connections::check_own`. */
function useMayShare() {
  return useContext(Access).whole;
}

const shares = (t?: Wanted) =>
  !!t && (t.advertiseRoutes.length > 0 || t.acceptRoutes);

export function Tailscale({ device, detail, act }: TabProps) {
  const [editing, setEditing] = useState(false);
  const wanted = detail.settings?.tailscale;
  const status = detail.report?.tailscale ?? create(TailscaleStatusSchema);
  const noRoom = detail.tailscaleProblem;
  const mayRemove = useMayShare() || !shares(wanted);
  const isForbidden = !!detail.report?.limits?.noTailscale;
  const { busy, error, run } = useAction();
  const set = (change: (old: Wanted) => Wanted | undefined) =>
    run(() =>
      act(() =>
        save(device.id, (s) => ({
          ...s,
          tailscale: s.tailscale && change(s.tailscale),
        })),
      ),
    );
  const isRunning = status.state !== "";
  const edit = (
    <Button
      className="edits"
      variant={wanted ? "light" : "filled"}
      leftSection={wanted && <IconPencil size={18} />}
      style={{ flexShrink: 0 }}
      disabled={!detail.fullControl || isForbidden}
      onClick={() => setEditing(true)}
    >
      {wanted ? "Edit" : "Set up Tailscale"}
    </Button>
  );

  return (
    <>
      {noRoom && wanted && (
        <Alert
          color="orange"
          icon={<IconAlertTriangle size={20} />}
          title={NO_ROOM}
        >
          <Stack gap="sm" align="flex-start">
            {noRoom}
            {mayRemove && (
              <Button
                className="edits"
                size="xs"
                loading={busy}
                onClick={() => set(() => undefined)}
              >
                Remove its settings
              </Button>
            )}
          </Stack>
        </Alert>
      )}
      {status.failure && !noRoom && !status.progress && (
        <Alert
          color="red"
          icon={<IconAlertTriangle size={20} />}
          title={<News text="The last change did not work" />}
        >
          <Stack gap="sm" align="flex-start">
            {status.failure}
            {wanted && (
              <Button
                className="edits"
                size="xs"
                loading={busy}
                // Has to be applied like any other change.
                onClick={() => set((t) => ({ ...t, attempt: t.attempt + 1 }))}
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
          <News text={`${status.progress}…`} />
        </Alert>
      )}
      {status.state === "NeedsLogin" && !status.progress && (
        <Login status={status} />
      )}

      {!wanted && !isRunning ? (
        <Card>
          <EmptyState
            icon={<IconTopologyStar3 />}
            title={noRoom ? NO_ROOM : "Reach this router from anywhere"}
            description={
              isForbidden
                ? "This router does not allow it. Only someone on the router itself can change that."
                : noRoom
                  ? `${noRoom} Another router of the site can offer its networks instead.`
                  : detail.fullControl
                    ? `Tailscale connects your devices over an encrypted private network, without opening ports. ${installs(status)}`
                    : "Update the agent of this router to set up Tailscale from here."
            }
          >
            {!noRoom && <EmptyState.Actions>{edit}</EmptyState.Actions>}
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
          <Facts
            facts={[
              ["Name", status.name],
              ["Tailnet", status.tailnet],
              ["Addresses", status.addresses.join(", ")],
              [
                "Offers to the tailnet",
                wanted &&
                  ([
                    ...wanted.advertiseRoutes,
                    ...(wanted.advertiseExitNode ? ["exit node"] : []),
                  ].join(", ") ||
                    "Only the router itself"),
              ],
              [
                "Version",
                status.small
                  ? `${status.version}, small build`
                  : status.version,
              ],
              [
                "Stored in",
                status.inMemory &&
                  "Memory, downloaded again after each restart",
              ],
            ]}
          />
          {status.problems.length > 0 && !status.progress && (
            <Alert color="orange" icon={<IconAlertTriangle size={20} />}>
              <Bullets size="sm">
                {status.problems.map((problem) => (
                  <Bullets.Item key={problem}>{problem}</Bullets.Item>
                ))}
              </Bullets>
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
          <List
            items={status.peers}
            id={(p) => p.address + p.name}
            title="Name"
            name={(p) => p.name}
            columns={[
              {
                title: "Status",
                cell: (p) => (
                  <Status color={p.online ? "green" : "gray"}>
                    {p.online ? "Online" : "Offline"}
                  </Status>
                ),
              },
              { title: "Address", cell: (p) => p.address },
              { title: "System", cell: (p) => p.os },
            ]}
          />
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

function installs(status: TailscaleStatus) {
  if (status.inMemory)
    return "It does not fit on the flash of this router, so it will be in memory, and the router downloads it again after each restart.";
  if (status.small)
    return "The router installs a small build of it by itself, which takes 4 MB of flash and about 15 MB of memory.";
  return "The router installs it by itself.";
}

function State({ status }: { status: TailscaleStatus }) {
  const [color, label] = STATES[status.state] ?? [
    "gray",
    status.state || "Not running",
  ];
  return <Status color={color}>{label}</Status>;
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
export function lanNetwork({ detail }: TabProps) {
  const name = lanOf(detail);
  const lan = entries(detail, "network", "interface").find(
    (e) => e.name === name,
  );
  const now = detail.report?.interfaces.find((i) => i.name === name);
  // With its size in the config, or as it is right now.
  const address = [one(lan, "ipaddr").split(" ")[0], ...(now?.addresses ?? [])]
    // IPv6 would not fit below.
    .find((a) => /^[\d.]+\/\d+$/.test(a ?? ""));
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
  const mayShare = useMayShare();
  const [draft, setDraft] = useState<Wanted>(
    old ??
      create(TailscaleSchema, {
        advertiseRoutes: lan && mayShare ? [lan] : [],
      }),
  );
  const set = (change: Partial<Wanted>) => setDraft({ ...draft, ...change });
  const server = (
    <TextInput
      label="Control server"
      description="Only if you run your own, such as Headscale."
      placeholder="https://controlplane.tailscale.com"
      type="url"
      value={draft.loginServer}
      onChange={(e) => set({ loginServer: e.target.value.trim() })}
    />
  );
  return (
    <FormDialog
      title={old ? "Tailscale" : "Set up Tailscale"}
      act={act}
      action={() => save(device.id, (s) => ({ ...s, tailscale: draft }))}
      onClose={onClose}
      onSaved={onClose}
      remove={
        old && (mayShare || !shares(old))
          ? {
              label: "Leave the tailnet",
              action: () =>
                save(device.id, (s) => ({ ...s, tailscale: undefined })),
            }
          : undefined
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
      <FieldGroup title="Sharing">
        <TagsInput
          label="Networks to offer"
          disabled={!mayShare}
          description={
            !mayShare
              ? NOT_THEIRS
              : lan
                ? `Others in the tailnet reach devices in them. Your LAN is ${lan}.`
                : "Others in the tailnet reach devices in them."
          }
          data={lan ? [lan] : []}
          splitChars={[",", " "]}
          value={draft.advertiseRoutes}
          onChange={(advertiseRoutes) => set({ advertiseRoutes })}
        />
        <Switch
          labelPosition="left"
          label="Offer to be an exit node"
          description="Others in the tailnet can use the internet connection of this router."
          checked={draft.advertiseExitNode}
          onChange={(e) => set({ advertiseExitNode: e.target.checked })}
        />
        <Switch
          labelPosition="left"
          label="Reach networks that others offer"
          disabled={!mayShare}
          description={
            mayShare ? "Devices in your LAN can use them too." : NOT_THEIRS
          }
          checked={draft.acceptRoutes}
          onChange={(e) => set({ acceptRoutes: e.target.checked })}
        />
      </FieldGroup>
      <FieldGroup title="Advanced">
        {old?.loginServer ? server : <Rare>{server}</Rare>}
      </FieldGroup>
    </FormDialog>
  );
}
