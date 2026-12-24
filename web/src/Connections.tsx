import {
  Button,
  Checkbox,
  PasswordInput,
  Stack,
  Switch,
  Text,
  TextInput,
} from "@mantine/core";
import { IconMapPin, IconPencil, IconPlus } from "@tabler/icons-react";
import { useEffect, useState } from "react";
import type {
  ConnectedSite,
  Device,
  Site,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import { Review } from "./Review";
import { Rare } from "./router/Edit";
import { ErrorNotice, FormDialog, List, Section, Status, useLoad } from "./ui";

/** Which sites reach each other over Tailscale. */
export function Connections({
  sites,
  devices,
  act,
}: {
  sites: Site[];
  devices: Device[];
  act: Act;
}) {
  const states = devices.map((d) => `${d.id} ${d.config} ${d.online}`).join();
  const { data, error, reload } = useLoad(api.connections, [states]);
  const [open, setOpen] = useState<"edit" | "review">();
  const shown = data?.sites.filter((s) => s.connected || s.waitsFor) ?? [];
  const isUsed = shown.length > 0;
  // Someone approves the networks somewhere else, and wants to see here if that is all.
  useEffect(() => {
    if (!isUsed) return;
    const timer = setInterval(reload, 15_000);
    return () => clearInterval(timer);
  });
  const nameOf = (id: bigint) => data?.sites.find((s) => s.id === id)?.name;
  return (
    <Section
      title="Connected sites"
      about="Devices reach those at other sites over Tailscale, through the routers."
      action={
        <Button
          className="edits"
          variant="light"
          style={{ flexShrink: 0 }}
          disabled={!data}
          leftSection={
            isUsed ? <IconPencil size={18} /> : <IconPlus size={18} />
          }
          onClick={() => setOpen("edit")}
        >
          {isUsed ? "Edit connections" : "Connect sites"}
        </Button>
      }
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      <List
        items={shown}
        id={(s) => s.id}
        title="Name"
        name={(s) => s.name}
        icon={() => <IconMapPin size={20} stroke={1.6} />}
        href={(s) => `#routers/${s.deviceId}/tailscale`}
        columns={[
          { title: "Status", cell: (s) => <State site={s} /> },
          {
            title: "Offers",
            cell: (s) =>
              s.offers
                .filter((o) => o.offered)
                .map((o) => o.network)
                .join(", "),
          },
          {
            title: "Reaches",
            cell: (s) =>
              s.reaches.length > 0 && <Reached site={s} nameOf={nameOf} />,
          },
        ]}
      />
      {open === "edit" && data && (
        <ConnectForm
          sites={data.sites}
          act={act}
          onClose={() => setOpen(undefined)}
          onSaved={() => {
            reload();
            setOpen("review");
          }}
        />
      )}
      {open === "review" && (
        <Review
          of="connections"
          name="Connected sites"
          allSites={sites}
          act={act}
          onClose={() => setOpen(undefined)}
        />
      )}
    </Section>
  );
}

function State({ site }: { site: ConnectedSite }) {
  if (site.problem) return <Status color="red">{site.problem}</Status>;
  if (site.waitsFor) return <Status color="orange">{site.waitsFor}</Status>;
  return <Status color="green">Connected</Status>;
}

function Reached({
  site,
  nameOf,
}: {
  site: ConnectedSite;
  nameOf: (site: bigint) => string | undefined;
}) {
  const good = site.reaches.filter((r) => !r.problem);
  return (
    <Stack gap={2}>
      {good.length > 0 && (
        <Status color="green">
          {good.map((r) => nameOf(r.site)).join(", ")}
        </Status>
      )}
      {site.reaches
        .filter((r) => r.problem)
        .map((r) => (
          <Status key={r.site} color="orange">
            {nameOf(r.site)}: {r.problem}
          </Status>
        ))}
    </Stack>
  );
}

function ConnectForm({
  sites,
  act,
  onClose,
  onSaved,
}: {
  sites: ConnectedSite[];
  act: Act;
  onClose: () => void;
  onSaved: () => void;
}) {
  const offered = (s: ConnectedSite) =>
    s.connected ? s.offers.filter((o) => o.offered).map((o) => o.network) : [];
  const [before] = useState(new Map(sites.map((s) => [s.id, offered(s)])));
  const [chosen, setChosen] = useState(before);
  const [authKey, setAuthKey] = useState("");
  const [loginServer, setLoginServer] = useState("");
  const of = (id: bigint) => chosen.get(id) ?? [];
  const set = (id: bigint, networks: string[]) =>
    setChosen(new Map(chosen).set(id, networks));
  const isNew = sites.some((s) => s.isNew && of(s.id).length > 0);
  return (
    <FormDialog
      title="Connect sites"
      save="Save and review"
      act={act}
      action={() => {
        // The others may have been changed by someone else.
        const changed = [...chosen].filter(
          ([id, networks]) => `${networks}` !== `${before.get(id) ?? []}`,
        );
        return api.connect({
          sites: changed.map(([id, networks]) => ({ id, networks })),
          authKey,
          loginServer,
        });
      }}
      onClose={onClose}
      onSaved={onSaved}
    >
      <Text size="sm" c="dimmed">
        Devices at these sites reach each other. Networks next to the LAN, such
        as one for guests, stay out of it. Nothing changes on the routers before
        you have seen what will.
      </Text>
      {sites.map((site) => {
        const networks = of(site.id);
        const [first] = site.offers;
        return (
          <Stack key={site.id} gap="xs">
            <Switch
              labelPosition="left"
              label={site.name}
              description={site.problem || first?.network}
              disabled={!site.connected && (!!site.problem || !first)}
              checked={networks.length > 0}
              onChange={(e) =>
                set(site.id, e.target.checked && first ? [first.network] : [])
              }
            />
            {networks.length > 0 && site.offers.length > 1 && (
              <Checkbox.Group
                label={`Networks of ${site.name}`}
                value={networks}
                onChange={(chosen) => set(site.id, chosen)}
              >
                <Stack gap="xs" mt="xs">
                  {site.offers.map((o) => (
                    <Checkbox
                      key={o.network}
                      value={o.network}
                      label={o.name ? `${o.network} (${o.name})` : o.network}
                    />
                  ))}
                </Stack>
              </Checkbox.Group>
            )}
          </Stack>
        );
      })}
      {isNew && (
        <>
          <PasswordInput
            label="Auth key"
            description="For routers without Tailscale. Create one in its admin console that can be used more than once. Without it, you get a link to log in for each router."
            placeholder="tskey-auth-…"
            autoComplete="off"
            value={authKey}
            onChange={(e) => setAuthKey(e.target.value.trim())}
          />
          <Rare>
            <TextInput
              label="Control server"
              description="Only if you run your own, such as Headscale."
              placeholder="https://controlplane.tailscale.com"
              type="url"
              value={loginServer}
              onChange={(e) => setLoginServer(e.target.value.trim())}
            />
          </Rare>
        </>
      )}
    </FormDialog>
  );
}
