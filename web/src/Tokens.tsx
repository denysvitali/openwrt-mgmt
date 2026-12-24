import {
  Button,
  Code as Inline,
  NativeSelect,
  Text,
  TextInput,
} from "@mantine/core";
import { IconPlus, IconTrash } from "@tabler/icons-react";
import { useState } from "react";
import type {
  EnrollmentToken,
  Site,
  Token,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import { dateTime } from "./format";
import {
  Actions,
  Code,
  Dialog,
  ErrorNotice,
  FormDialog,
  IconButton,
  List,
  Section,
  useLoad,
} from "./ui";

const EXPIRY = [
  { value: "7", label: "In a week" },
  { value: "30", label: "In 30 days" },
  { value: "90", label: "In 90 days" },
  { value: "365", label: "In a year" },
];

/** What routers use to ask whether they may join a site. */
export function TokenSection({ site, act }: { site: Site; act: Act }) {
  const { data, error, reload } = useLoad(api.tokens, []);
  const [adding, setAdding] = useState(false);
  const [removing, setRemoving] = useState<Token>();
  const tokens = data?.tokens.filter((t) => t.siteId === site.id) ?? [];
  return (
    <Section
      title="Tokens for new routers"
      about="For images that have the agent already, or a script that sets up many routers. You still approve each router."
      action={
        <Button
          variant="default"
          className="edits"
          leftSection={<IconPlus size={18} />}
          onClick={() => setAdding(true)}
        >
          Add token
        </Button>
      }
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      <List
        items={tokens}
        id={(t) => t.id}
        title="Name"
        name={(t) => t.name || "For one router"}
        columns={[
          {
            title: "Joined",
            cell: (t) =>
              `${t.routers}${t.maxRouters ? ` of ${t.maxRouters}` : ""}`,
          },
          { title: "Created by", cell: (t) => t.createdBy },
          { title: "Expires", cell: (t) => dateTime(t.expiresAt) },
        ]}
        actions={(t) => (
          <IconButton
            label={`Revoke ${t.name || "token"}`}
            onClick={() => setRemoving(t)}
          >
            <IconTrash size={18} />
          </IconButton>
        )}
      />
      {adding && (
        <TokenForm
          site={site}
          act={act}
          onClose={() => {
            setAdding(false);
            reload();
          }}
        />
      )}
      {removing && (
        <FormDialog
          title="Revoke token"
          save="Revoke"
          danger
          act={act}
          action={() => api.removeToken(removing.id)}
          onClose={() => setRemoving(undefined)}
          onSaved={() => {
            setRemoving(undefined);
            reload();
          }}
        >
          <Text>
            No router can join with{" "}
            <strong>{removing.name || "this token"}</strong> anymore. Those that
            did stay.
          </Text>
        </FormDialog>
      )}
    </Section>
  );
}

function TokenForm({
  site,
  act,
  onClose,
}: {
  site: Site;
  act: Act;
  onClose: () => void;
}) {
  const [name, setName] = useState("");
  const [days, setDays] = useState("30");
  const [max, setMax] = useState("");
  const [created, setCreated] = useState<EnrollmentToken>();
  if (created)
    return (
      <Dialog title={`Token ${name}`} kind="wide" onClose={onClose}>
        <Text>
          Copy this now, it is shown only once. Put it into the image as{" "}
          <Inline>/etc/config/openwrt-mgmt</Inline>, for example in the folder{" "}
          <Inline>files</Inline> of the image builder. A router that starts with
          it asks to join {site.name}.
        </Text>
        <Code label="/etc/config/openwrt-mgmt" text={created.config} />
        <Text size="sm" c="dimmed">
          Do not make the image from a router that has joined already. It has a
          key in <Inline>/etc/openwrt-mgmt</Inline>, and each router needs its
          own.
        </Text>
        <Actions>
          <Button onClick={onClose}>Done</Button>
        </Actions>
      </Dialog>
    );
  return (
    <FormDialog
      title="Add token"
      save="Create token"
      act={act}
      action={async () => {
        const limits = { days: Number(days), maxRouters: Number(max) };
        setCreated(await api.addToken(site.id, { name, ...limits }));
      }}
      onClose={onClose}
      onSaved={() => {}}
    >
      <TextInput
        label="Name"
        required
        maxLength={64}
        placeholder="Image for shops"
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
      <NativeSelect
        label="Expires"
        value={days}
        onChange={(e) => setDays(e.target.value)}
        data={EXPIRY}
      />
      <TextInput
        type="number"
        label="For at most"
        description="Routers. Leave this empty for any number."
        min={1}
        max={2000}
        value={max}
        onChange={(e) => setMax(e.target.value)}
      />
    </FormDialog>
  );
}
