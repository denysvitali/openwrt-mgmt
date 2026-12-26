import { Anchor } from "@mantine/core";
import {
  IconAlertTriangle,
  IconArrowBackUp,
  IconBan,
  IconCheck,
  IconDatabaseImport,
  IconDownload,
  IconGitCompare,
  IconKey,
  IconMapPin,
  IconPencil,
  IconPointFilled,
  IconRotate,
  IconRouter,
  IconServer2,
  IconUser,
  IconWifi,
  IconWorld,
} from "@tabler/icons-react";
import { useState } from "react";
import { type Event, EventKind } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import { dayTitle, time } from "./format";
import { type Column, ErrorNotice, List, Section, Status, useLoad } from "./ui";
import { foldUpdates } from "./updates";

export const WHAT: Record<EventKind, string> = {
  [EventKind.UNSPECIFIED]: "Something else",
  [EventKind.ENROLLED]: "Router asked to join",
  [EventKind.APPROVED]: "Router approved",
  [EventKind.REMOVED]: "Router removed",
  [EventKind.SETTINGS_SAVED]: "Router settings saved",
  [EventKind.IMPORTED]: "Imported to the site",
  [EventKind.CONFIG_APPLIED]: "Changes applied",
  [EventKind.CONFIG_CANCELLED]: "Changes cancelled",
  [EventKind.CONFIG_WORKS]: "Changes work",
  [EventKind.CONFIG_FAILED]: "Changes failed",
  [EventKind.UPDATE_REQUESTED]: "Agent update requested",
  [EventKind.UPDATED]: "Agent updated",
  [EventKind.UPDATE_FAILED]: "Agent update failed",
  [EventKind.RESTARTED]: "Router restarted",
  [EventKind.NEW_ADDRESS]: "New address",
  [EventKind.SCANNED]: "Looked for other Wi-Fi",
  [EventKind.CONFIG_CONTINUED]: "Changes continued on the other routers",
  [EventKind.CONFIG_KEPT]: "Changes kept",
  [EventKind.CONFIG_UNDONE]: "Changes taken back",
  [EventKind.RESTART_REQUESTED]: "Restart requested",
  [EventKind.CLIENT_DISCONNECTED]: "Device taken off the Wi-Fi",
  [EventKind.CONFIG_PLANNED]: "Changes planned",
  [EventKind.CONFIG_STARTED]: "Planned changes started early",
  [EventKind.OPENWRT_CHECKED]: "Looked for a newer OpenWrt",
  [EventKind.OPENWRT_REQUESTED]: "Upgrade of OpenWrt requested",
  [EventKind.OPENWRT_UPGRADED]: "Other version of OpenWrt",
  [EventKind.OPENWRT_FAILED]: "Upgrade of OpenWrt failed",
  [EventKind.REPLACED]: "Took the place of another router",
  [EventKind.MOVED]: "Moved to another site",
  [EventKind.SITE_ADDED]: "Site added",
  [EventKind.SITE_REMOVED]: "Site removed",
  [EventKind.SITE_SAVED]: "Site settings saved",
  [EventKind.TOKEN_REMOVED]: "Token for new routers revoked",
  [EventKind.TOKEN_ADDED]: "Token for new routers made",
  [EventKind.AUTO_UPDATE_ON]: "Agent updates turned on",
  [EventKind.AUTO_UPDATE_OFF]: "Agent updates turned off",
  [EventKind.ROLLING_UPDATES_ON]: "Rolling updates turned on",
  [EventKind.ROLLING_UPDATES_OFF]: "Rolling updates turned off",
  [EventKind.SETTINGS_COPIED]: "Settings of another site copied",
  [EventKind.BLUEPRINT_JOINED]: "Site follows a blueprint",
  [EventKind.BLUEPRINT_LEFT]: "Site left its blueprint",
  [EventKind.BLUEPRINT_FOLLOWED]: "Taken from the blueprint again",
  [EventKind.WINDOW_SAVED]: "Window for changes saved",
  [EventKind.WINDOW_REMOVED]: "Window for changes removed",
  [EventKind.BLUEPRINT_ADDED]: "Blueprint added",
  [EventKind.BLUEPRINT_SAVED]: "Blueprint saved",
  [EventKind.BLUEPRINT_REMOVED]: "Blueprint removed",
  [EventKind.ORG_ADDED]: "Organization added",
  [EventKind.ORG_RENAMED]: "Organization renamed",
  [EventKind.MEMBER_SAVED]: "Access given or changed",
  [EventKind.MEMBER_JOINED]: "Joined",
  [EventKind.MEMBER_REMOVED]: "Access removed",
  [EventKind.INVITATION_DECLINED]: "Invitation declined",
  [EventKind.INVITATION_REMOVED]: "Invitation withdrawn",
  [EventKind.KEY_ADDED]: "API key added",
  [EventKind.KEY_REMOVED]: "API key removed",
  [EventKind.WEBHOOK_SAVED]: "Notifications set up",
  [EventKind.WEBHOOK_REMOVED]: "Notifications turned off",
  [EventKind.DATABASE_RESTORED]: "Database restored or replaced",
  [EventKind.SWITCH_ADDED]: "Switch added",
  [EventKind.SWITCH_SAVED]: "Switch saved",
  [EventKind.SWITCH_REMOVED]: "Switch removed",
  [EventKind.SWITCH_CHANGED]: "Settings of a switch changed",
};

const ICONS: Partial<Record<EventKind, typeof IconCheck>> = {
  [EventKind.ENROLLED]: IconRouter,
  [EventKind.APPROVED]: IconRouter,
  [EventKind.REMOVED]: IconRouter,
  [EventKind.SETTINGS_SAVED]: IconPencil,
  [EventKind.IMPORTED]: IconDatabaseImport,
  [EventKind.CONFIG_APPLIED]: IconGitCompare,
  [EventKind.CONFIG_CONTINUED]: IconGitCompare,
  [EventKind.CONFIG_CANCELLED]: IconBan,
  [EventKind.CONFIG_WORKS]: IconCheck,
  [EventKind.CONFIG_KEPT]: IconCheck,
  [EventKind.CONFIG_UNDONE]: IconArrowBackUp,
  [EventKind.UPDATE_REQUESTED]: IconDownload,
  [EventKind.UPDATED]: IconDownload,
  [EventKind.RESTARTED]: IconRotate,
  [EventKind.RESTART_REQUESTED]: IconRotate,
  [EventKind.NEW_ADDRESS]: IconWorld,
  [EventKind.SCANNED]: IconWifi,
  [EventKind.SITE_ADDED]: IconMapPin,
  [EventKind.SITE_REMOVED]: IconMapPin,
  [EventKind.SITE_SAVED]: IconPencil,
  [EventKind.TOKEN_ADDED]: IconKey,
  [EventKind.TOKEN_REMOVED]: IconKey,
  [EventKind.AUTO_UPDATE_ON]: IconDownload,
  [EventKind.AUTO_UPDATE_OFF]: IconDownload,
  [EventKind.ROLLING_UPDATES_ON]: IconDownload,
  [EventKind.ROLLING_UPDATES_OFF]: IconDownload,
  [EventKind.MEMBER_SAVED]: IconUser,
  [EventKind.MEMBER_JOINED]: IconUser,
  [EventKind.MEMBER_REMOVED]: IconUser,
  [EventKind.INVITATION_DECLINED]: IconUser,
  [EventKind.INVITATION_REMOVED]: IconUser,
  [EventKind.KEY_ADDED]: IconKey,
  [EventKind.KEY_REMOVED]: IconKey,
  [EventKind.SWITCH_ADDED]: IconServer2,
  [EventKind.SWITCH_SAVED]: IconServer2,
  [EventKind.SWITCH_REMOVED]: IconServer2,
  [EventKind.SWITCH_CHANGED]: IconServer2,
};

const hasFailed = ({ kind }: Event) =>
  kind === EventKind.CONFIG_FAILED || kind === EventKind.UPDATE_FAILED;

function EventIcon({ event }: { event: Event }) {
  if (hasFailed(event))
    return <IconAlertTriangle size={18} color="var(--mantine-color-red-6)" />;
  const Icon = ICONS[event.kind] ?? IconPointFilled;
  return <Icon size={18} stroke={1.6} />;
}

/** What happened, also to things that are gone, and who did it. */
export function Events({
  of = "",
  known,
  loadedAt,
}: {
  /** What `api.events` takes. */
  of?: string;
  /** Whether a router or site is still there. Without it, all are the same one. */
  known?: (event: Event) => boolean;
  loadedAt?: Date;
}) {
  const minute = Math.floor((loadedAt?.getTime() ?? 0) / 60_000);
  const { data, error } = useLoad(() => api.events(of), [of, minute]);
  const [older, setOlder] = useState<{ events: Event[]; more: boolean }>();
  const [failed, setFailed] = useState("");
  // The first page moves on while the others stay.
  const events = [
    ...new Map(
      [...(data?.events ?? []), ...(older?.events ?? [])].map((e) => [e.id, e]),
    ).values(),
  ];
  const last = events.at(-1);
  async function loadOlder() {
    try {
      const page = await api.events(of, last?.id);
      setOlder({ events: [...events, ...page.events], more: page.more });
      setFailed("");
    } catch (e) {
      setFailed((e as Error).message);
    }
  }
  const about: Column<Event> = {
    title: "About",
    plain: true,
    cell: (event) => {
      const { deviceId, siteId, name } = event;
      if (siteId === undefined) return name;
      const text = name || "Unnamed router";
      if (!known?.(event)) return text;
      return (
        <Anchor
          size="sm"
          href={deviceId ? `#routers/${deviceId}` : `#sites/${siteId}`}
        >
          {text}
        </Anchor>
      );
    },
  };
  return (
    <Section
      title="Events"
      about={
        data?.events.length === 0
          ? "Nothing happened yet."
          : "What happened in the last year, and who did it"
      }
    >
      {(error || failed) && <ErrorNotice>{error || failed}</ErrorNotice>}
      <List
        items={foldUpdates(events, EventKind.UPDATED, (e) => dayTitle(e.at))}
        id={(e) => e.id}
        title="What"
        name={(e) => WHAT[e.kind] ?? WHAT[EventKind.UNSPECIFIED]}
        icon={(e) => <EventIcon event={e} />}
        group={(e) => dayTitle(e.at)}
        columns={[
          { title: "Time", plain: true, cell: (e) => time(e.at) },
          ...(known ? [about] : []),
          {
            title: "Details",
            plain: true,
            cell: (e) =>
              hasFailed(e) ? (
                <Status color="red">{e.detail || "Failed"}</Status>
              ) : (
                e.detail
              ),
          },
          { title: "By", cell: (e) => e.actor },
        ]}
        loadMore={(older ?? data)?.more ? loadOlder : undefined}
      />
    </Section>
  );
}
