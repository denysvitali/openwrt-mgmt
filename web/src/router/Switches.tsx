import {
  List as Bullets,
  Button,
  Card,
  EmptyState,
  Group,
  PasswordInput,
  Stack,
  Text,
  TextInput,
  Title,
} from "@mantine/core";
import {
  IconExternalLink,
  IconPencil,
  IconPlus,
  IconServer2,
} from "@tabler/icons-react";
import { useState } from "react";
import {
  type Device,
  type Switch,
  type SwitchPort,
  SwitchState,
} from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "../App";
import * as api from "../api";
import { bitRate, dateTime, duration, linkSpeed } from "../format";
import { Changes } from "../Review";
import {
  Dialog,
  DownUp,
  ErrorNotice,
  Facts,
  FormDialog,
  List,
  Section,
  Status,
  useLoad,
} from "../ui";
import type { TabProps } from "./Edit";
import { SwitchCharts } from "./SwitchCharts";

const STATES: Record<SwitchState, [string, string]> = {
  [SwitchState.UNSPECIFIED]: ["gray", "Waiting for the router"],
  [SwitchState.ONLINE]: ["green", "Online"],
  [SwitchState.SILENT]: ["red", "Does not answer"],
  [SwitchState.WRONG_PASSWORD]: ["red", "Wrong password"],
  [SwitchState.NOT_SWOS]: ["red", "Not a switch with SwOS"],
  [SwitchState.ELSEWHERE]: ["red", "Not in a network of the router"],
  [SwitchState.REPLACED]: ["red", "Another switch"],
  [SwitchState.ROUTER_OFFLINE]: ["gray", "Router is offline"],
};

const HELP: Partial<Record<SwitchState, string>> = {
  [SwitchState.WRONG_PASSWORD]:
    "The router tries again every ten minutes, or once you change the password here.",
  [SwitchState.ELSEWHERE]:
    "The router only reads switches in its own private networks. Check the address, or add the switch to another router.",
  [SwitchState.REPLACED]:
    "Another switch than before has this address. If you replaced it, remove this one and add the new one.",
};

const nameOf = (item: Switch) => item.name || item.address;

function State({ item }: { item: Switch }) {
  const [color, label] = STATES[item.state];
  return <Status color={color}>{label}</Status>;
}

export function Switches({
  device,
  act,
  loadedAt,
}: TabProps & { loadedAt?: Date }) {
  const { data, error, reload } = useLoad(
    () => api.switches(device.id),
    [device.id, loadedAt],
  );
  const [shown, setShown] = useState<bigint>();
  const [editing, setEditing] = useState<bigint>();
  /** The address to start with. */
  const [adding, setAdding] = useState<string>();
  const switches = data?.switches ?? [];
  const find = (id?: bigint) => switches.find((s) => s.id === id);
  const [open, edited] = [find(shown), find(editing)];
  const add = (
    <Button
      className="edits"
      variant={switches.length ? "light" : "filled"}
      style={{ flexShrink: 0 }}
      leftSection={switches.length > 0 && <IconPlus size={18} />}
      disabled={!data || !!data.problem}
      onClick={() => setAdding("")}
    >
      {switches.length ? "Add" : "Add a switch"}
    </Button>
  );
  return (
    <>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {data && switches.length === 0 && (
        <Card>
          <EmptyState
            icon={<IconServer2 />}
            title="See the switches next to this router"
            description={
              data.problem ||
              "For switches from MikroTik with SwOS. The router reads their ports, VLANs and settings every minute, and never changes them."
            }
          >
            {!data.problem && <EmptyState.Actions>{add}</EmptyState.Actions>}
          </EmptyState>
        </Card>
      )}
      {switches.length > 0 && (
        <Section
          title="Switches"
          about={
            data?.problem ||
            "The router reads them every minute, and never changes them."
          }
          action={add}
        >
          <List
            items={switches}
            id={(s) => s.id}
            title="Name"
            name={nameOf}
            icon={() => <IconServer2 size={18} />}
            columns={[
              { title: "Status", cell: (s) => <State item={s} />, plain: true },
              {
                title: "Config",
                cell: (s) =>
                  s.warnings.length > 0 && (
                    <Status color="orange">Needs a look</Status>
                  ),
              },
              {
                title: "Ports",
                cell: (s) =>
                  s.state === SwitchState.ONLINE &&
                  `${s.ports.filter((p) => p.up).length} of ${s.ports.length} in use`,
              },
              { title: "Address", cell: (s) => s.address },
              { title: "Model", cell: (s) => s.model, minor: true },
            ]}
            onShow={(s) => setShown(s.id)}
          />
        </Section>
      )}
      {data && !data.problem && data.found.length > 0 && (
        <Section
          title="Found nearby"
          about="Also made by MikroTik. The router cannot tell whether they have SwOS until you add them."
        >
          <List
            items={data.found}
            id={(f) => f.address}
            title="Address"
            name={(f) => f.address}
            icon={() => <IconServer2 size={18} />}
            columns={[{ title: "MAC address", cell: (f) => f.mac }]}
            actions={(f) => (
              <Button
                className="edits"
                variant="default"
                size="xs"
                aria-label={`Add ${f.address}`}
                onClick={() => setAdding(f.address)}
              >
                Add
              </Button>
            )}
          />
        </Section>
      )}
      {open && !edited && (
        <Details
          device={device}
          item={open}
          onEdit={() => setEditing(open.id)}
          onClose={() => setShown(undefined)}
        />
      )}
      {(adding !== undefined || edited) && (
        <SwitchForm
          device={device}
          item={edited}
          address={edited?.address ?? adding ?? ""}
          act={act}
          onClose={() => {
            setAdding(undefined);
            setEditing(undefined);
          }}
          onSaved={() => {
            setAdding(undefined);
            setEditing(undefined);
            setShown(undefined);
            reload();
          }}
        />
      )}
    </>
  );
}

function SwitchForm({
  device,
  item,
  address: first,
  act,
  onClose,
  onSaved,
}: {
  device: Device;
  item?: Switch;
  address: string;
  act: Act;
  onClose: () => void;
  onSaved: () => void;
}) {
  const [address, setAddress] = useState(first);
  const [password, setPassword] = useState("");
  const moved = !!item && address.trim() !== item.address;
  return (
    <FormDialog
      title={item ? nameOf(item) : "Add a switch"}
      save={item ? "Save" : "Add"}
      act={act}
      action={() => api.saveSwitch(device.id, item?.id, { address, password })}
      onClose={onClose}
      onSaved={onSaved}
      remove={item && { action: () => api.removeSwitch(device.id, item.id) }}
    >
      <TextInput
        label="Address"
        description="In one of the networks of this router"
        placeholder="192.168.1.2"
        required
        autoComplete="off"
        spellCheck={false}
        value={address}
        onChange={(e) => setAddress(e.target.value)}
      />
      <PasswordInput
        label="Password"
        description="Of the user admin on the switch. It is stored encrypted, and the router only keeps it in memory."
        placeholder={item && !moved ? "Unchanged" : undefined}
        required={moved}
        autoComplete="new-password"
        value={password}
        onChange={(e) => setPassword(e.target.value)}
      />
      <Text size="sm" c="dimmed">
        SwOS has no HTTPS and no other users. So keep its web page in a network
        that you trust.
      </Text>
    </FormDialog>
  );
}

const portName = (port: SwitchPort) =>
  // What they are called on a new switch.
  !port.name || port.name === `Port${port.number}`
    ? `Port ${port.number}`
    : `${port.number} · ${port.name}`;

/** What is on the other end, as far as anyone knows. */
function behind({ leadsTo, clients }: SwitchPort) {
  if (leadsTo.length > 0) return leadsTo.join(", ");
  const [first, ...more] = clients;
  if (!first) return "";
  if (more.length > 0) return `${clients.length} devices`;
  return first.name || first.mac;
}

function vlansOf({ defaultVlan, vlans }: SwitchPort) {
  const others = vlans.filter((v) => v !== defaultVlan);
  const all = others.length ? `, also ${others.join(", ")}` : "";
  return defaultVlan ? `${defaultVlan}${all}` : vlans.join(", ");
}

function Details({
  device,
  item,
  onEdit,
  onClose,
}: {
  device: Device;
  item: Switch;
  onEdit: () => void;
  onClose: () => void;
}) {
  const [all, setAll] = useState(false);
  const live = item.state === SwitchState.ONLINE;
  const used = item.ports.filter((p) => p.up);
  const ports = all || !live ? item.ports : used;
  // Those behind another switch are shown there.
  const devices = item.ports
    .filter((p) => p.leadsTo.length === 0)
    .flatMap((p) => p.clients.map((c) => ({ ...c, port: portName(p) })));
  const help = HELP[item.state];
  return (
    <Dialog title={nameOf(item)} kind="wide" onClose={onClose}>
      <Group justify="space-between" gap="sm">
        <State item={item} />
        <Group gap="xs">
          <Button
            component="a"
            href={`http://${item.address}/`}
            target="_blank"
            rel="noreferrer"
            variant="default"
            size="xs"
            leftSection={<IconExternalLink size={16} />}
          >
            Open SwOS
          </Button>
          <Button
            className="edits"
            variant="light"
            size="xs"
            leftSection={<IconPencil size={16} />}
            onClick={onEdit}
          >
            Edit
          </Button>
        </Group>
      </Group>
      {help && <Text size="sm">{help}</Text>}
      {item.warnings.length > 0 && (
        <div>
          <Status color="orange">Needs a look</Status>
          <Bullets size="sm" spacing={4} mt={4}>
            {item.warnings.map((warning) => (
              <Bullets.Item key={warning}>{warning}</Bullets.Item>
            ))}
          </Bullets>
        </div>
      )}
      <Facts
        facts={[
          ["Model", item.model],
          ["SwOS", item.version],
          ["Address", item.address],
          ["MAC address", item.mac],
          ["Serial number", item.serial],
          ["Running for", live && duration(Number(item.uptimeSecs))],
          [
            "Temperature",
            item.temperature !== undefined && `${item.temperature} °C`,
          ],
          ["Last read", !live && item.readAt > 0n && dateTime(item.readAt)],
        ]}
      />
      {item.ports.length > 0 && (
        <Stack gap="xs">
          <Title order={3} size="sm">
            Ports
          </Title>
          <List
            items={ports}
            id={(p) => p.number}
            title="Port"
            name={portName}
            columns={[
              {
                title: "Link",
                cell: (p) =>
                  p.disabled ? (
                    <Status color="gray">Turned off</Status>
                  ) : !live ? (
                    ""
                  ) : p.up ? (
                    <Status color="green">{linkSpeed(p.speed)}</Status>
                  ) : (
                    <Status color="gray">Nothing</Status>
                  ),
              },
              { title: "VLAN", cell: vlansOf },
              { title: "Leads to", cell: behind },
              {
                title: "Traffic",
                cell: (p) =>
                  // What the switch sends is what the other end gets.
                  p.up &&
                  p.sentPerSec !== undefined &&
                  p.receivedPerSec !== undefined && (
                    <DownUp
                      down={bitRate(p.sentPerSec)}
                      up={bitRate(p.receivedPerSec)}
                    />
                  ),
              },
              {
                title: "Errors",
                cell: (p) => p.errors > 0n && String(p.errors),
                minor: true,
              },
            ]}
          />
          {live && used.length < item.ports.length && (
            <Button
              variant="subtle"
              size="xs"
              onClick={() => setAll(!all)}
              style={{ alignSelf: "flex-start" }}
            >
              {all
                ? "Only ports in use"
                : `Show all ${item.ports.length} ports`}
            </Button>
          )}
        </Stack>
      )}
      {item.readAt > 0n && (
        <SwitchCharts
          device={device}
          item={item}
          names={new Map(item.ports.map((p) => [`${p.number}`, portName(p)]))}
        />
      )}
      {devices.length > 0 && (
        <Stack gap="xs">
          <Title order={3} size="sm">
            Devices
          </Title>
          <List
            items={devices}
            id={(d) => `${d.port} ${d.mac} ${d.vlan}`}
            title="Device"
            name={(d) => d.name || d.mac}
            columns={[
              { title: "Port", cell: (d) => d.port },
              { title: "VLAN", cell: (d) => d.vlan },
              { title: "MAC address", cell: (d) => d.name && d.mac },
            ]}
          />
        </Stack>
      )}
      {item.vlans.length > 0 && (
        <Stack gap="xs">
          <Title order={3} size="sm">
            VLANs
          </Title>
          <List
            items={item.vlans}
            id={(v) => v.id}
            title="VLAN"
            name={(v) => (v.name ? `${v.id} · ${v.name}` : String(v.id))}
            columns={[
              { title: "Ports", cell: (v) => ranges(v.ports) || "None" },
            ]}
          />
        </Stack>
      )}
      <Past device={device} item={item} />
    </Dialog>
  );
}

/** Such as 2–4, 7. */
export function ranges(numbers: number[]) {
  const found: [number, number][] = [];
  for (const number of numbers) {
    const last = found.at(-1);
    if (last && last[1] + 1 === number) last[1] = number;
    else found.push([number, number]);
  }
  return found
    .map(([first, last]) => (first === last ? first : `${first}–${last}`))
    .join(", ");
}

/** What someone changed on the switch. */
function Past({ device, item }: { device: Device; item: Switch }) {
  const { data, error } = useLoad(
    () => api.switchChanges(device.id, item.id),
    [device.id, item.id, item.readAt],
  );
  const changes = data?.changes.filter((c) => c.lines.length > 0) ?? [];
  return (
    <Stack gap="xs">
      <Title order={3} size="sm">
        Changes
      </Title>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {data && changes.length === 0 && (
        <Text size="sm" c="dimmed">
          Nobody has changed its settings since it was added.
        </Text>
      )}
      {changes.map((change, i) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: two can be in the same second
        <div key={i}>
          <Text size="sm" fw={500}>
            {dateTime(change.at)}
          </Text>
          <Changes summary={[]} diff={change.lines} />
        </div>
      ))}
    </Stack>
  );
}
