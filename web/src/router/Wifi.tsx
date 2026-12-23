import { create } from "@bufbuild/protobuf";
import {
  Button,
  Card,
  Group,
  NativeSelect,
  SimpleGrid,
  Stack,
  Switch,
  Text,
} from "@mantine/core";
import { IconWifi } from "@tabler/icons-react";
import { type SubmitEvent, useContext, useState } from "react";
import type { Section as UciSection } from "../../gen/openwrt_mgmt/agent/v1/agent_pb";
import {
  type DeviceSettings,
  DeviceSettingsSchema,
  type Radio,
  RadioSchema,
} from "../../gen/openwrt_mgmt/settings/v1/settings_pb";
import { band, dbm } from "../format";
import { CanEdit, ErrorNotice, List, Section, Status, useAction } from "../ui";
import { RadioCharts } from "../WifiCharts";
import { one } from "./config";
import { EntryList, save, type TabProps } from "./Edit";
import { Scan } from "./Scan";

const scalar = ({ options }: UciSection, name: string) => {
  const value = options.find((o) => o.name === name)?.value;
  return value?.case === "scalar" ? value.value : "";
};

const BANDS: Record<
  string,
  { name: string; channels: number[]; widths: number[] }
> = {
  "2g": {
    name: "2.4 GHz",
    channels: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13],
    widths: [20, 40],
  },
  "5g": {
    name: "5 GHz",
    channels: [
      36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128,
      132, 136, 140, 144, 149, 153, 157, 161, 165,
    ],
    widths: [20, 40, 80, 160],
  },
  "6g": {
    name: "6 GHz",
    channels: Array.from({ length: 15 }, (_, i) => 5 + 16 * i),
    widths: [20, 40, 80, 160, 320],
  },
};

export function Wifi(props: TabProps & { loadedAt?: Date }) {
  const { device, detail, loadedAt } = props;
  const [scanning, setScanning] = useState(false);
  const accessPoints = detail.report?.accessPoints ?? [];
  const settings = detail.settings ?? create(DeviceSettingsSchema);
  return (
    <>
      <Section
        title="On the air"
        about={
          device.online
            ? accessPoints.length === 0
              ? "This router has no Wi-Fi turned on."
              : undefined
            : "The router is offline."
        }
        action={
          device.online &&
          accessPoints.length > 0 && (
            <Button
              className="edits"
              variant="default"
              onClick={() => setScanning(true)}
            >
              Networks nearby
            </Button>
          )
        }
      >
        <List
          items={accessPoints}
          id={(ap) => ap.interface}
          title="Name"
          name={(ap) => ap.ssid || ap.interface}
          icon={() => <IconWifi size={18} />}
          columns={[
            {
              title: "Band",
              cell: ({ frequencyMhz }) =>
                frequencyMhz ? (
                  band(frequencyMhz)
                ) : (
                  // For example without a country, or while it looks for radar.
                  <Status color="orange">Silent</Status>
                ),
            },
            {
              title: "Channel",
              cell: ({ channel, widthMhz }) =>
                widthMhz ? `${channel}, ${widthMhz} MHz` : channel || "–",
            },
            { title: "Clients", cell: (ap) => ap.stations.length },
            {
              title: "Noise",
              cell: ({ survey }) =>
                survey?.noiseDbm !== undefined && dbm(survey.noiseDbm),
              minor: true,
            },
            {
              title: "Power",
              cell: (ap) => ap.transmitPowerDbm > 0 && dbm(ap.transmitPowerDbm),
              minor: true,
            },
            { title: "Interface", cell: (ap) => ap.interface },
          ]}
        />
      </Section>
      {scanning && (
        <Scan
          device={device}
          detail={detail}
          onClose={() => setScanning(false)}
        />
      )}
      <RadioCharts device={device} loadedAt={loadedAt} />
      <Radios
        {...props}
        // Starts over with what was saved, also by someone else.
        key={JSON.stringify([settings.radios, settings.withoutWifi])}
        settings={settings}
      />
      <EntryList
        {...props}
        title="The router's own Wi-Fi"
        about="Import it to use it on all routers of the site. Here, you can only turn it on or off."
        empty="All Wi-Fi networks come from the site."
        icon={() => <IconWifi size={18} />}
        toggle={{ name: "disabled", not: true }}
        kind={{
          of: ["wireless", "wifi-iface"],
          noun: "Wi-Fi",
          fields: [],
          label: (e) => one(e, "ssid") || "Wi-Fi without a name",
        }}
        columns={[
          { title: "Radio", cell: (e) => one(e, "device") },
          { title: "Network", cell: (e) => one(e, "network") },
          {
            title: "Security",
            cell: (e) =>
              ["", "none"].includes(one(e, "encryption")) ? (
                <Status color="orange">Open</Status>
              ) : (
                "Password"
              ),
          },
        ]}
      />
    </>
  );
}

function Radios({
  device,
  detail,
  settings,
  act,
}: TabProps & { settings: DeviceSettings }) {
  const [radios, setRadios] = useState(settings.radios);
  const [withoutWifi, setWithoutWifi] = useState(settings.withoutWifi);
  const { busy, error, run } = useAction();
  const disabled = !useContext(CanEdit);
  const known = (detail.report?.radios ?? []).filter(
    (r) => BANDS[scalar(r, "band")],
  );
  const isChanged =
    radios !== settings.radios || withoutWifi !== settings.withoutWifi;

  function set(name: string, change: Partial<Radio>) {
    const old = radios.find((r) => r.name === name);
    const radio = { ...(old ?? create(RadioSchema, { name })), ...change };
    setRadios([...radios.filter((r) => r.name !== name), radio]);
  }

  function submit(event: SubmitEvent) {
    event.preventDefault();
    run(() =>
      act(() => save(device.id, (s) => ({ ...s, radios, withoutWifi }))),
    );
  }

  return (
    <form onSubmit={submit}>
      <Section
        title="Radios"
        action={
          isChanged && (
            <Button type="submit" className="edits" loading={busy}>
              Save
            </Button>
          )
        }
      >
        <Switch
          label="Use the site's Wi-Fi networks"
          disabled={disabled}
          checked={!withoutWifi}
          onChange={(e) => setWithoutWifi(!e.target.checked)}
        />
        <SimpleGrid cols={{ base: 1, md: 2 }}>
          {known.map((section) => {
            const { name } = section;
            const {
              channels,
              widths,
              name: title,
            } = BANDS[scalar(section, "band")] ?? {};
            const radio = radios.find((r) => r.name === name);
            return (
              <Card key={name} padding="md" radius="md">
                <Stack gap="sm">
                  <Group justify="space-between">
                    <Text fw={600}>
                      {title}{" "}
                      <Text span c="dimmed" size="sm">
                        {name}
                      </Text>
                    </Text>
                    <Switch
                      aria-label={`${title} is on`}
                      disabled={disabled}
                      checked={!radio?.disabled}
                      onChange={(e) =>
                        set(name, { disabled: !e.target.checked })
                      }
                    />
                  </Group>
                  <Group grow>
                    <NativeSelect
                      label="Channel"
                      disabled={disabled}
                      value={radio?.channel ?? ""}
                      onChange={(e) => set(name, { channel: e.target.value })}
                      data={[
                        {
                          value: "",
                          label: `Keep (${scalar(section, "channel") || "auto"})`,
                        },
                        { value: "auto", label: "Automatic" },
                        ...(channels ?? []).map(String),
                      ]}
                    />
                    <NativeSelect
                      label="Width"
                      disabled={disabled}
                      value={radio?.width ?? 0}
                      onChange={(e) =>
                        set(name, { width: Number(e.target.value) })
                      }
                      data={[
                        {
                          value: "0",
                          label: `Keep (${scalar(section, "htmode") || "default"})`,
                        },
                        ...(widths ?? []).map((w) => ({
                          value: String(w),
                          label: `${w} MHz`,
                        })),
                      ]}
                    />
                  </Group>
                </Stack>
              </Card>
            );
          })}
        </SimpleGrid>
        {error && <ErrorNotice>{error}</ErrorNotice>}
      </Section>
    </form>
  );
}
