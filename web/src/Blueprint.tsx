import { Button, NativeSelect, Text, TextInput } from "@mantine/core";
import { IconMapPin, IconSettings } from "@tabler/icons-react";
import { useState } from "react";
import type { Site, SiteDetail } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import { type Act, Loading } from "./App";
import * as api from "./api";
import {
  CountryField,
  type Editing,
  NetworkItems,
  SharedForm,
  saving,
  settingsOf,
  WifiItems,
} from "./Site";
import {
  ErrorNotice,
  FormDialog,
  Header,
  List,
  Section,
  Status,
  useLoad,
} from "./ui";

/** The settings that several sites share. */
export function Blueprint({ id, act }: { id: bigint; act: Act }) {
  const { data, error, reload } = useLoad(() => api.blueprint(id), [id]);
  // With what it was opened on, so that saving notices changes by others.
  const [editing, setEditing] = useState<Editing & { detail: SiteDetail }>();
  const detail = data?.detail;
  if (!detail) return error ? <ErrorNotice>{error}</ErrorNotice> : <Loading />;

  const edit = (what: Editing) => setEditing({ ...what, detail });
  const dialog = editing && {
    save: (detail: SiteDetail) => api.saveBlueprint(id, detail),
    act,
    detail: editing.detail,
    onClose: () => setEditing(undefined),
    onSaved: () => {
      setEditing(undefined);
      reload();
    },
  };
  return (
    <>
      <Header
        title={detail.name}
        back={{ href: "#sites", label: "Sites" }}
        about="Its sites follow every change here, once you apply it"
      >
        <Button
          variant="default"
          className="edits"
          style={{ flexShrink: 0 }}
          leftSection={<IconSettings size={18} />}
          onClick={() => edit({ kind: "site" })}
        >
          Edit blueprint
        </Button>
      </Header>
      <Section
        title="Sites"
        about={
          data.sites.length === 0
            ? 'None yet. Choose "Use a blueprint" in the settings of a site.'
            : "What is different in a site stays when the blueprint changes"
        }
      >
        <List
          items={data.sites}
          id={(s) => s.id}
          title="Name"
          name={(s) => s.name}
          icon={() => <IconMapPin size={18} />}
          href={(s) => `#sites/${s.id}`}
          columns={[
            {
              title: "Different there",
              cell: (s) =>
                s.differences.length > 0 ? (
                  s.differences.join("; ")
                ) : (
                  <Status color="green">Nothing</Status>
                ),
            },
          ]}
        />
      </Section>
      <WifiItems detail={detail} ofBlueprint edit={edit} />
      <NetworkItems detail={detail} ofBlueprint edit={edit} />

      {dialog && editing.kind === "site" && (
        <BlueprintForm {...dialog} id={id} />
      )}
      {dialog && <SharedForm {...dialog} ofBlueprint editing={editing} />}
    </>
  );
}

function BlueprintForm({
  id,
  ...props
}: Parameters<typeof saving>[0] & { id: bigint }) {
  const settings = settingsOf(props.detail);
  const [name, setName] = useState(props.detail.name);
  const [country, setCountry] = useState(settings.country);
  return (
    <FormDialog
      {...saving(props, () => ({ name, settings: { ...settings, country } }))}
      title="Edit blueprint"
      remove={{
        label: "Remove blueprint",
        action: async () => {
          await api.removeBlueprint(id);
          location.hash = "#sites";
        },
      }}
    >
      <TextInput
        label="Name"
        required
        maxLength={64}
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
      <CountryField
        value={country}
        none="Leave what each site has"
        onChange={setCountry}
      />
      <Text size="sm" c="dimmed">
        If you remove the blueprint, its sites keep everything as their own.
      </Text>
    </FormDialog>
  );
}

export function AddBlueprint({
  sites,
  act,
  onClose,
}: {
  sites: Site[];
  act: Act;
  onClose: () => void;
}) {
  const [name, setName] = useState("");
  const [from, setFrom] = useState("0");
  const free = sites.filter((s) => !s.blueprintId);
  return (
    <FormDialog
      title="Add blueprint"
      save="Add blueprint"
      act={act}
      action={async () => {
        const { id } = await api.addBlueprint(name, BigInt(from));
        location.hash = `#blueprints/${id}`;
      }}
      onClose={onClose}
      onSaved={onClose}
    >
      <TextInput
        label="Name"
        placeholder="Shops"
        required
        pattern=".*\S.*"
        maxLength={64}
        autoComplete="off"
        data-autofocus
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
      <NativeSelect
        label="Start with"
        description="A site you choose becomes the first one to follow the blueprint. Nothing changes on its routers."
        value={from}
        onChange={(e) => setFrom(e.target.value)}
        data={[
          { value: "0", label: "Nothing" },
          ...free.map((s) => ({
            value: String(s.id),
            label: `The Wi-Fi and networks of ${s.name}`,
          })),
        ]}
      />
    </FormDialog>
  );
}
