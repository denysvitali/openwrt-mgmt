import {
  Alert,
  Button,
  Group,
  Loader,
  NativeSelect,
  NumberInput,
  Text,
} from "@mantine/core";
import {
  IconAlertTriangle,
  IconInfoCircle,
  IconPlus,
  IconWorld,
} from "@tabler/icons-react";
import { useState } from "react";
import type { DeviceSettings } from "../../gen/openwrt_mgmt/settings/v1/settings_pb";
import { News } from "../announce";
import { linkSpeed } from "../format";
import { ErrorNotice, FormDialog, List, Section, useAction } from "../ui";
import {
  change,
  type Entry,
  entries,
  isOn,
  lanOf,
  newEntry,
  one,
  remove,
} from "./config";
import { EntryBadge, save, type TabProps } from "./Edit";

/** What the router uses for shaping. It takes no other script from here. */
const START = {
  enabled: ["1"],
  qdisc: ["cake"],
  script: ["piece_of_cake.qos"],
  linklayer: ["ethernet"],
  overhead: ["44"],
};

/** The devices of networks that can lead to the internet, that in use first. */
function uplinks({ detail }: TabProps) {
  const inUse = detail.report?.uplinkDevice ?? "";
  const found = entries(detail, "network", "interface")
    .filter(
      (e) =>
        !e.fromSite &&
        e.state !== "removed" &&
        !["loopback", lanOf(detail)].includes(e.name) &&
        one(e, "proto") !== "none",
    )
    .map((e) => {
      const device = one(e, "device");
      const value = one(e, "proto") === "pppoe" ? `pppoe-${e.name}` : device;
      return { value, label: `${e.name} (${value})` };
    })
    // Not those that are the same as another one.
    .filter(({ value }) => value && !value.startsWith("@"));
  return found.sort(
    (a, b) => Number(b.value === inUse) - Number(a.value === inUse),
  );
}

const defaultsOf = ({ detail }: TabProps) =>
  entries(detail, "firewall", "defaults")[0];

const isOffloading = (props: TabProps) =>
  isOn(one(defaultsOf(props), "flow_offloading"), false);

/** Shaping does not see connections that are offloaded. */
function withoutOffloading(props: TabProps, settings: DeviceSettings) {
  const defaults = defaultsOf(props);
  if (!defaults || !isOffloading(props)) return settings;
  const off = { flow_offloading: { values: ["0"], list: false } };
  return change(settings, defaults, off, "Firewall defaults");
}

/** Whether the router has all that its config needs. */
export function Software({ detail }: Pick<TabProps, "detail">) {
  const { progress, problem } = detail.report?.software ?? {};
  if (progress)
    return (
      <Alert color="blue" icon={<Loader size={18} />}>
        <News text="The router installs what its config needs. This takes a few minutes." />
      </Alert>
    );
  if (!problem) return null;
  return (
    <Alert
      color="orange"
      icon={<IconAlertTriangle size={20} />}
      title="The router lacks what its config needs"
    >
      {problem}.
    </Alert>
  );
}

export function Shaping(props: TabProps) {
  const { device, detail, act } = props;
  const [editing, setEditing] = useState<Entry>();
  const { busy, error, run } = useAction();
  const queues = entries(detail, "sqm", "queue").filter((e) =>
    isOn(one(e, "enabled"), true),
  );
  if (detail.settings?.accessPoint && queues.length === 0) return null;
  const speed = (option: string) => (e: Entry) =>
    linkSpeed(Number(one(e, option)) / 1000);

  return (
    <Section
      title="Traffic shaping"
      about={
        detail.canInstall
          ? "Keeps calls and games from lagging while someone else uses all of the line."
          : "Update the agent of this router to keep calls and games from lagging while someone else uses all of the line."
      }
      action={
        queues.length === 0 &&
        detail.canInstall && (
          <Button
            className="edits"
            variant="light"
            style={{ flexShrink: 0 }}
            leftSection={<IconPlus size={18} />}
            onClick={() => setEditing(newEntry("sqm", "queue", START))}
          >
            Set up
          </Button>
        )
      }
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      <Software {...props} />
      {queues.length > 0 && isOffloading(props) && (
        <Alert color="orange" icon={<IconAlertTriangle size={20} />}>
          <Group justify="space-between" gap="sm">
            <Text size="sm" flex="1 1 240px">
              Flow offloading is on, and shaping does not see these connections.
            </Text>
            <Button
              className="edits"
              size="xs"
              loading={busy}
              onClick={() =>
                run(() =>
                  act(() =>
                    save(device.id, (s) => withoutOffloading(props, s)),
                  ),
                )
              }
            >
              Turn it off
            </Button>
          </Group>
        </Alert>
      )}
      <List
        items={queues}
        id={(e) => e.key}
        title="Device"
        name={(e) => one(e, "interface")}
        icon={() => <IconWorld size={18} />}
        badge={(e) => <EntryBadge entry={e} device={device} />}
        columns={[
          { title: "Download", cell: speed("download") },
          { title: "Upload", cell: speed("upload") },
        ]}
        removed={(e) => e.state === "removed" || e.state === "lost"}
        onOpen={(e) =>
          detail.canInstall && e.state !== "removed" && e.state !== "lost"
            ? () => setEditing(e)
            : undefined
        }
      />
      {editing && (
        <ShapingForm
          {...props}
          entry={editing}
          onClose={() => setEditing(undefined)}
        />
      )}
    </Section>
  );
}

function ShapingForm({
  entry,
  onClose,
  ...props
}: TabProps & { entry: Entry; onClose: () => void }) {
  const { device, act } = props;
  const isNew = entry.key === "new";
  const choices = uplinks(props);
  const known = one(entry, "interface");
  if (known && !choices.some((c) => c.value === known))
    choices.unshift({ value: known, label: known });
  const [uplink, setUplink] = useState(known || (choices[0]?.value ?? ""));
  const inMbit = (option: string) => Number(one(entry, option)) / 1000 || "";
  const [download, setDownload] = useState<string | number>(inMbit("download"));
  const [upload, setUpload] = useState<string | number>(inMbit("upload"));
  const values = {
    ...(isNew ? START : {}),
    interface: [uplink],
    download: [String(Math.round(Number(download) * 1000))],
    upload: [String(Math.round(Number(upload) * 1000))],
  };
  const changes = Object.fromEntries(
    Object.entries(values).map(([name, values]) => [
      name,
      { values, list: false },
    ]),
  );
  const label = `traffic shaping for ${uplink}`;
  const speed = {
    required: true,
    hideControls: true,
    suffix: " Mbit/s",
    // The router refuses less.
    min: 0.5,
    max: 10000,
    decimalScale: 1,
    allowNegative: false,
  };
  return (
    <FormDialog
      title="Traffic shaping"
      act={act}
      action={() =>
        save(device.id, (s) =>
          change(withoutOffloading(props, s), entry, changes, label),
        )
      }
      onClose={onClose}
      onSaved={onClose}
      remove={
        isNew
          ? undefined
          : {
              label: "Turn it off",
              action: () => save(device.id, (s) => remove(s, entry, label)),
            }
      }
    >
      <NativeSelect
        label="Internet connection"
        required
        value={uplink}
        onChange={(e) => setUplink(e.target.value)}
        data={choices}
      />
      <NumberInput
        {...speed}
        label="Download"
        description="About 90% of what a speed test shows. With more, it does not help."
        value={download}
        onChange={setDownload}
      />
      <NumberInput
        {...speed}
        label="Upload"
        value={upload}
        onChange={setUpload}
      />
      <Alert color="blue" icon={<IconInfoCircle size={20} />}>
        {isNew &&
          "The router first installs SQM from OpenWrt, which takes about 1 MB of flash. "}
        {isOffloading(props) &&
          "This turns off flow offloading, which shaping cannot work with. "}
        Small routers may not keep up with a fast line. Look at the load of the
        router afterwards.
      </Alert>
    </FormDialog>
  );
}
