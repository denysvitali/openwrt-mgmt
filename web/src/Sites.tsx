import { Button, Card, EmptyState, TextInput } from "@mantine/core";
import { IconMapPin, IconPlus, IconTemplate } from "@tabler/icons-react";
import { useState } from "react";
import type {
  Blueprint,
  Device,
  Site,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import { AddBlueprint } from "./Blueprint";
import { urgency } from "./Devices";
import { needsReview } from "./Review";
import { FormDialog, Header, List, Section, Status } from "./ui";

export function Sites({
  sites,
  blueprints,
  devices,
  act,
  onAddRouter,
}: {
  sites: Site[];
  blueprints: Blueprint[];
  devices: Device[];
  act: Act;
  onAddRouter: (site: Site) => void;
}) {
  const [adding, setAdding] = useState<"site" | "blueprint">();
  const add = (
    <Button
      className="edits"
      leftSection={<IconPlus size={18} />}
      onClick={() => setAdding("site")}
    >
      Add site
    </Button>
  );
  return (
    <>
      <Header
        title="Sites"
        about="Places with routers that share their Wi-Fi and networks"
      >
        {sites.length > 0 && add}
      </Header>
      {sites.length === 0 && (
        <Card>
          <EmptyState
            icon={<IconMapPin />}
            title="Add your first site"
            description="A site is a place with routers, such as a home or an office. Once you have one, you can add routers to it."
          >
            <EmptyState.Actions>{add}</EmptyState.Actions>
          </EmptyState>
        </Card>
      )}
      {sites.length > 0 && (
        <Card padding={0}>
          <List
            items={sites
              .map((site) => ({
                ...site,
                devices: devices.filter((d) => d.siteId === site.id),
              }))
              .sort((a, b) => worst(a.devices) - worst(b.devices))}
            id={(s) => s.id}
            title="Name"
            name={(s) => s.name}
            href={(s) => `#sites/${s.id}`}
            icon={() => <IconMapPin size={20} stroke={1.6} />}
            columns={[
              {
                title: "Status",
                cell: ({ devices }) => <Health devices={devices} />,
              },
              {
                title: "Routers",
                cell: (s) => s.devices.filter((d) => d.approved).length,
              },
              {
                title: "Wi-Fi clients",
                cell: (s) =>
                  s.devices.reduce(
                    (n, d) => n + (d.summary?.wifiClients ?? 0),
                    0,
                  ),
              },
              {
                title: "Agent updates",
                cell: (s) =>
                  `${s.autoUpdate ? "Automatic" : "By hand"}${s.rollingUpdates ? ", rolling" : ""}`,
              },
            ]}
            actions={(site) => (
              <Button
                className="edits"
                variant="subtle"
                size="compact-sm"
                aria-label={`Add router to ${site.name}`}
                onClick={() => onAddRouter(site)}
              >
                Add router
              </Button>
            )}
          />
        </Card>
      )}
      {(sites.length > 1 || blueprints.length > 0) && (
        <Section
          title="Blueprints"
          about="Wi-Fi and networks that several sites share. Change them once, and review all routers together."
          action={
            <Button
              className="edits"
              variant="light"
              style={{ flexShrink: 0 }}
              leftSection={<IconPlus size={18} />}
              onClick={() => setAdding("blueprint")}
            >
              Add blueprint
            </Button>
          }
        >
          <List
            items={blueprints}
            id={(b) => b.id}
            title="Name"
            name={(b) => b.name}
            icon={() => <IconTemplate size={20} stroke={1.6} />}
            href={(b) => `#blueprints/${b.id}`}
            columns={[
              {
                title: "Sites",
                cell: (b) => sites.filter((s) => s.blueprintId === b.id).length,
              },
            ]}
          />
        </Section>
      )}
      {adding === "site" && (
        <AddSite sites={sites} act={act} onClose={() => setAdding(undefined)} />
      )}
      {adding === "blueprint" && (
        <AddBlueprint
          sites={sites}
          act={act}
          onClose={() => setAdding(undefined)}
        />
      )}
    </>
  );
}

const worst = (devices: Device[]) => Math.min(2, ...devices.map(urgency));

function Health({ devices }: { devices: Device[] }) {
  const approved = devices.filter((d) => d.approved);
  const pending = devices.length - approved.length;
  const offline = approved.filter((d) => !d.online).length;
  const review = approved.filter(needsReview).length;
  if (pending) return <Status color="orange">{pending} to approve</Status>;
  if (offline) return <Status color="red">{offline} offline</Status>;
  if (review) return <Status color="orange">{review} to review</Status>;
  if (approved.length === 0) return <Status color="gray">No routers</Status>;
  return <Status color="green">All online</Status>;
}

function AddSite({
  sites,
  act,
  onClose,
}: {
  sites: Site[];
  act: Act;
  onClose: () => void;
}) {
  const [name, setName] = useState("");
  return (
    <FormDialog
      title="Add site"
      save="Add site"
      act={act}
      action={async () => {
        // The server ignores a name it already has, without an error.
        if (sites.some((s) => s.name === name.trim()))
          throw new Error("You already have a site with this name");
        await api.addSite(name.trim());
      }}
      onClose={onClose}
      onSaved={onClose}
    >
      <TextInput
        label="Name"
        placeholder="Office"
        required
        pattern=".*\S.*"
        maxLength={64}
        autoComplete="off"
        data-autofocus
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
    </FormDialog>
  );
}
