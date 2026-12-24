import { Anchor, Button, Group, Text, Timeline } from "@mantine/core";
import { IconCheck } from "@tabler/icons-react";
import { useContext, useState } from "react";
import type {
  Device,
  SiteDetail,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import { CanEdit, nameOf, Section } from "./ui";

/** Whether this admin still has to be told how to set up a site. */
export function useGuide(id: bigint, detail?: SiteDetail) {
  const settings = detail?.settings;
  const key = `guide-hidden-${id}`;
  const canEdit = useContext(CanEdit);
  const [hidden, setHidden] = useState(() => !!localStorage.getItem(key));
  // From the first change on, the bar with changes says how it goes on.
  const isSetUp =
    !!settings &&
    settings.wifi.length +
      settings.networks.length +
      settings.reservations.length >
      0;
  return {
    guided: canEdit && !hidden && !isSetUp && !!detail && !detail.unavailable,
    hide: () => {
      localStorage.setItem(key, "yes");
      setHidden(true);
    },
  };
}

/** The way from an empty site to routers with its Wi-Fi. */
export function Guide({
  devices,
  onAddRouter,
  onAddWifi,
  onHide,
}: {
  /** Of the site. */
  devices: Device[];
  onAddRouter: () => void;
  onAddWifi: () => void;
  onHide: () => void;
}) {
  const routers = devices.filter((d) => d.approved);
  const pending = devices.length > routers.length;
  // The one that most likely has the Wi-Fi of the site already.
  const source = routers.find((d) => !d.accessPoint) ?? routers[0];
  const has = routers.length > 0;
  return (
    <Section
      title="Set up this site"
      action={
        <Button
          variant="subtle"
          color="gray"
          size="compact-sm"
          onClick={onHide}
        >
          Hide
        </Button>
      }
    >
      <Timeline bulletSize={26} lineWidth={2} active={has ? 0 : -1}>
        <Timeline.Item
          bullet={has ? <IconCheck size={16} /> : 1}
          title="Add a router"
        >
          {pending && !has ? (
            <Text size="sm" c="dimmed">
              One waits for you to{" "}
              <Anchor href="#routers" inherit underline="always">
                approve it
              </Anchor>
              .
            </Text>
          ) : (
            !has && (
              <>
                <Text size="sm" c="dimmed">
                  It keeps its config. Only what you apply here changes it.
                </Text>
                <Button mt="xs" onClick={onAddRouter}>
                  Add router
                </Button>
              </>
            )
          )}
        </Timeline.Item>
        <Timeline.Item bullet={2} title="Check its role">
          <Text size="sm" c="dimmed">
            The gateway connects the site to the internet and hands out
            addresses. All others are access points.
          </Text>
          {routers.map((d) => (
            <Text key={d.id} size="sm">
              <Anchor href={`#routers/${d.id}/network`} inherit>
                {nameOf(d)}
              </Anchor>{" "}
              looks like {d.accessPoint ? "an access point" : "a gateway"}
            </Text>
          ))}
        </Timeline.Item>
        <Timeline.Item bullet={3} title="Share the Wi-Fi">
          <Text size="sm" c="dimmed">
            Every router of the site gets it. Take over what a router has, or
            start with a new one.
          </Text>
          {source && (
            <Group gap="xs" mt="xs">
              <Button component="a" href={`#routers/${source.id}/import`}>
                Import from {nameOf(source)}
              </Button>
              <Button variant="default" onClick={onAddWifi}>
                New Wi-Fi
              </Button>
            </Group>
          )}
        </Timeline.Item>
        <Timeline.Item bullet={4} title="Review and apply">
          <Text size="sm" c="dimmed">
            A bar at the end of the page then leads to what would change on each
            router. Until you apply it, nothing does.
          </Text>
        </Timeline.Item>
      </Timeline>
    </Section>
  );
}
