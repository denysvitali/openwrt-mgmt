import {
  Anchor,
  Badge,
  Button,
  Card,
  Group,
  Code as Inline,
  Loader,
  NativeSelect,
  Stack,
  Text,
  Timeline,
} from "@mantine/core";
import { IconCheck } from "@tabler/icons-react";
import { type SubmitEvent, useEffect, useId, useState } from "react";
import type {
  Device,
  EnrollmentToken,
  Site,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import { installCommand, oldInstallCommand } from "./Agent";
import type { Act } from "./App";
import { announce } from "./announce";
import * as api from "./api";
import {
  Actions,
  Code,
  Dialog,
  ErrorNotice,
  Key,
  nameOf,
  useAction,
} from "./ui";

const TOKEN_MS = 60 * 60 * 1000;

/** An open dialog. The device list is polled, `known` tells what is new. */
export type Adding = {
  /** Chosen already, if it was opened from a site. */
  site?: Site;
  created?: {
    site: Site;
    token: EnrollmentToken;
    expires: number;
    known: Set<bigint>;
  };
};

export function AddRouter({
  adding: { site, created },
  setAdding,
  sites,
  devices,
  latest,
  act,
}: {
  adding: Adding;
  setAdding: (adding?: Adding) => void;
  sites: Site[];
  devices: Device[];
  /** Agent version to install. */
  latest: string;
  act: Act;
}) {
  const only = sites.length === 1 ? sites[0] : undefined;
  const [siteId, setSiteId] = useState(String((site ?? only)?.id ?? ""));
  const [confirming, setConfirming] = useState(false);
  const { busy, error, run } = useAction();

  const found = devices.filter(
    (d) => d.site === created?.site.name && !created.known.has(d.id),
  );
  // Checked again on every poll.
  const expired = created !== undefined && Date.now() > created.expires;
  const waiting = created !== undefined && !expired && found.length === 0;

  useEffect(() => {
    if (!waiting) return;
    const onLeave = (event: Event) => event.preventDefault();
    addEventListener("beforeunload", onLeave);
    return () => {
      removeEventListener("beforeunload", onLeave);
      setConfirming(false);
    };
  }, [waiting]);

  function close() {
    if (waiting) setConfirming(true);
    else if (!busy) setAdding(undefined);
  }

  function createToken(event: SubmitEvent) {
    event.preventDefault();
    const chosen = sites.find((s) => String(s.id) === siteId);
    if (!chosen) return;
    run(() =>
      act(async () => {
        // The polled list may miss a router that was added just now.
        const before = await api.overview();
        const token = await api.addToken(chosen.id);
        setAdding({
          site: chosen,
          created: {
            site: chosen,
            token,
            expires: Date.now() + TOKEN_MS,
            known: new Set(before.devices.map((d) => d.id)),
          },
        });
      }),
    );
  }

  if (!created)
    return (
      <Dialog title="Add router" kind="side" onClose={close}>
        <form onSubmit={createToken}>
          <Stack>
            <Text size="sm">
              You need a router with OpenWrt 25.12 that is connected to the
              internet, and a shell on it, for example over SSH. You run two
              commands there, and then approve the router here. Routers with
              OpenWrt 23.05 or 24.10 can only be monitored.
            </Text>
            <NativeSelect
              label="Site"
              required
              value={siteId}
              onChange={(e) => setSiteId(e.target.value)}
            >
              <option value="" disabled>
                Choose a site
              </option>
              {sites.map((s) => (
                <option key={s.id} value={String(s.id)}>
                  {s.name}
                </option>
              ))}
            </NativeSelect>
            <Text size="sm" c="dimmed">
              The router needs a token to join this site. Anyone who has the
              token can ask to join for one hour, so create it when you are
              ready to set up the router.
            </Text>
            {error && <ErrorNotice>{error}</ErrorNotice>}
            <Actions>
              <Button variant="default" disabled={busy} onClick={close}>
                Cancel
              </Button>
              <Button type="submit" loading={busy}>
                Create token
              </Button>
            </Actions>
          </Stack>
        </form>
      </Dialog>
    );

  const until = new Date(created.expires).toLocaleTimeString([], {
    hour: "2-digit",
    minute: "2-digit",
  });
  const approved = found.length > 0 && found.every((d) => d.approved);

  return (
    <Dialog
      title={`Add router to ${created.site.name}`}
      kind="wide"
      onClose={close}
    >
      <Timeline
        active={approved ? 2 : found.length > 0 ? 1 : -1}
        bulletSize={28}
        lineWidth={2}
      >
        <Timeline.Item
          bullet={found.length > 0 ? <IconCheck size={16} /> : "1"}
          title="Install the agent"
        >
          <Stack gap="xs">
            <Text size="sm" c="dimmed">
              Run this in a shell on the router:
            </Text>
            <Code label="Install command" text={installCommand(latest)} />
            <Text size="sm" c="dimmed">
              With OpenWrt 23.05 or 24.10, run this instead:
            </Text>
            <Code
              label="Command for OpenWrt 23.05 and 24.10"
              text={oldInstallCommand(latest)}
            />
            <Text size="sm" c="dimmed">
              If the download fails with error 404, the architecture of the
              router is not supported. There are packages for 64-bit x86 and
              ARM, ARMv7 with an FPU, and MIPS 24Kc and 74Kc.
            </Text>
          </Stack>
        </Timeline.Item>
        <Timeline.Item
          bullet={found.length > 0 ? <IconCheck size={16} /> : "2"}
          title="Connect it"
        >
          <Stack gap="xs">
            <Text size="sm" c="dimmed">
              Run this on the router too. The token in it is shown only once and
              works until {until}.
            </Text>
            <Code label="Connect commands" text={commands(created.token)} />
          </Stack>
        </Timeline.Item>
        <Timeline.Item
          bullet={approved ? <IconCheck size={16} /> : "3"}
          title="Approve it"
        >
          <Stack gap="xs">
            <div role="status">
              {waiting && (
                <Group gap="xs">
                  <Loader size="xs" />
                  <Text size="sm">Waiting for the router…</Text>
                </Group>
              )}
              {found.length > 0 && !approved && (
                <Text size="sm">
                  A new router asks to join. Approve it if it is yours.
                </Text>
              )}
              {approved && (
                <Text size="sm">
                  You are all set. If the router already has its own Wi-Fi and
                  networks, you can bring them to the site. The page of{" "}
                  <Anchor
                    href={`#sites/${created.site.id}`}
                    inherit
                    underline="always"
                    // It may be the page below.
                    onClick={() => setAdding(undefined)}
                  >
                    {created.site.name}
                  </Anchor>{" "}
                  says what comes next.
                </Text>
              )}
              {expired && found.length === 0 && (
                <Text size="sm">
                  The token has expired and no router has joined.
                </Text>
              )}
            </div>
            {waiting && (
              <Text size="sm" c="dimmed">
                It shows up here a few seconds after the commands ran. If it
                does not, run <Inline>logread -e openwrt-mgmt</Inline> on the
                router to see why.
              </Text>
            )}
            {found.map((device) => (
              <Found key={device.id} device={device} act={act} />
            ))}
          </Stack>
        </Timeline.Item>
      </Timeline>
      {confirming ? (
        <Actions>
          <Text id="add-router-confirm" size="sm" flex="1 1 300px">
            <strong>Close before the router has joined?</strong> You cannot see
            these commands again. If you already ran them, the router still
            shows up under Routers.
          </Text>
          <Button variant="default" onClick={() => setAdding(undefined)}>
            Close anyway
          </Button>
          <Button
            aria-describedby="add-router-confirm"
            autoFocus
            onClick={() => setConfirming(false)}
          >
            Keep open
          </Button>
        </Actions>
      ) : (
        <Actions>
          {expired && found.length === 0 && (
            <Button onClick={() => setAdding({ site })}>Start again</Button>
          )}
          <Button variant="default" onClick={close}>
            {approved ? "Done" : "Close"}
          </Button>
        </Actions>
      )}
    </Dialog>
  );
}

function Found({ device, act }: { device: Device; act: Act }) {
  const { busy, error, run } = useAction();
  const keyId = useId();
  return (
    <Card padding="md" radius="md">
      <Group justify="space-between">
        <div>
          <Group gap="xs">
            <Text fw={650}>{nameOf(device)}</Text>
            {device.approved && <Badge color="green">Approved</Badge>}
          </Group>
          <Text size="sm" c="dimmed">
            {device.model}
          </Text>
          <Text size="sm" component="div">
            Key <Key id={keyId} value={device.fingerprint} />
          </Text>
        </div>
        {device.approved ? (
          <Button component="a" href={`#routers/${device.id}/import`}>
            Import its config
          </Button>
        ) : (
          <Button
            loading={busy}
            aria-label={`Approve ${nameOf(device)}`}
            aria-describedby={keyId}
            onClick={async () => {
              if (await run(() => act(() => api.approve(device.id))))
                announce(`${nameOf(device)} is approved`);
            }}
          >
            Approve
          </Button>
        )}
      </Group>
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </Card>
  );
}

function commands({ url, token }: EnrollmentToken) {
  return `uci set openwrt-mgmt.agent.url='${url}'
uci set openwrt-mgmt.agent.token='${token}'
uci set openwrt-mgmt.agent.enabled='1'
uci commit openwrt-mgmt
/etc/init.d/openwrt-mgmt restart`;
}
