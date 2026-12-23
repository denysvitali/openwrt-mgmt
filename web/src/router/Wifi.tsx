import { create } from "@bufbuild/protobuf";
import {
  Badge,
  Button,
  Card,
  Group,
  Code as Inline,
  NativeSelect,
  SimpleGrid,
  Stack,
  Switch,
  Text,
  ThemeIcon,
} from "@mantine/core";
import { IconWifi } from "@tabler/icons-react";
import { type SubmitEvent, useState } from "react";
import type { Section as UciSection } from "../../gen/openwrt_mgmt/agent/v1/agent_pb";
import {
  type DeviceSettings,
  DeviceSettingsSchema,
  type Radio,
  RadioSchema,
} from "../../gen/openwrt_mgmt/settings/v1/settings_pb";
import { band } from "../format";
import { ErrorNotice, Row, Section, useAction } from "../ui";
import { one } from "./config";
import { EntryList, save, type TabProps } from "./Edit";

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

export function Wifi(props: TabProps) {
  const { device, detail } = props;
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
      >
        {accessPoints.length > 0 && (
          <ul className="rows">
            {accessPoints.map((ap) => (
              <Row
                key={ap.interface}
                icon={
                  <ThemeIcon variant="light" color="green" size="lg">
                    <IconWifi size={18} />
                  </ThemeIcon>
                }
                title={ap.ssid}
                facts={
                  <>
                    <span>{band(ap.frequencyMhz)}</span>
                    <span>Channel {ap.channel}</span>
                    <span>
                      {ap.stations.length}{" "}
                      {ap.stations.length === 1 ? "client" : "clients"}
                    </span>
                  </>
                }
              />
            ))}
          </ul>
        )}
      </Section>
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
        facts={(e) => (
          <>
            <Inline>{one(e, "device")}</Inline>
            <span>{one(e, "network")}</span>
            {["", "none"].includes(one(e, "encryption")) && (
              <Badge color="orange">Open</Badge>
            )}
          </>
        )}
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
                      checked={!radio?.disabled}
                      onChange={(e) =>
                        set(name, { disabled: !e.target.checked })
                      }
                    />
                  </Group>
                  <Group grow>
                    <NativeSelect
                      label="Channel"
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
