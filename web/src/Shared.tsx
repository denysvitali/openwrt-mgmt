import { Anchor, Button, Group, NativeSelect, Text } from "@mantine/core";
import { IconCopy, IconTemplate } from "@tabler/icons-react";
import { useState } from "react";
import type {
  Blueprint,
  Inherited,
  Site,
  SiteDetail,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import { FormDialog, List, Section, Status } from "./ui";

type Props = {
  site: Site;
  /** All of the organization. */
  sites: Site[];
  blueprints: Blueprint[];
  detail: SiteDetail;
  act: Act;
  onSaved: () => void;
};

/** What a site has from others: its blueprint, or a copy. */
export function Shared(props: Props) {
  const { site, sites, blueprints, detail, act } = props;
  const [asking, setAsking] = useState<
    "copy" | "join" | "leave" | Inherited | undefined
  >();
  const blueprint = blueprints.find((b) => b.id === site.blueprintId);
  const canCopy = sites.length > 1;
  const canJoin = !blueprint && blueprints.length > 0;
  if (!blueprint && !canCopy && !canJoin) return null;
  const dialog = {
    act,
    onClose: () => setAsking(undefined),
    onSaved: () => {
      setAsking(undefined);
      props.onSaved();
    },
  };
  const different = detail.inherited.filter((i) => !i.id || i.changed.length);
  return (
    <Section
      title="Shared settings"
      about={
        blueprint ? (
          <>
            Wi-Fi, networks and the country follow the blueprint{" "}
            <Anchor size="sm" href={`#blueprints/${blueprint.id}`}>
              {blueprint.name}
            </Anchor>
            , except for what is different here.
          </>
        ) : (
          "Sites with the same Wi-Fi and networks can share them."
        )
      }
      action={
        <Group gap="xs" className="edits">
          {canCopy && (
            <Button
              variant="light"
              leftSection={<IconCopy size={18} />}
              onClick={() => setAsking("copy")}
            >
              Copy from a site
            </Button>
          )}
          {canJoin && (
            <Button
              variant="light"
              leftSection={<IconTemplate size={18} />}
              onClick={() => setAsking("join")}
            >
              Use a blueprint
            </Button>
          )}
          {blueprint && (
            <Button variant="default" onClick={() => setAsking("leave")}>
              Leave blueprint
            </Button>
          )}
        </Group>
      }
    >
      <List
        items={different}
        id={(i) => i.item}
        title="Different here"
        name={(i) => i.name}
        icon={() => <IconTemplate size={18} />}
        columns={[
          {
            title: "What",
            cell: (i) =>
              i.id ? (
                i.changed.join(", ")
              ) : (
                <Status color="gray">Left out</Status>
              ),
          },
        ]}
        onOpen={(i) => () => setAsking(i)}
      />
      {asking === "copy" && <Copy {...props} {...dialog} />}
      {asking === "join" && <Join {...props} {...dialog} />}
      {asking === "leave" && (
        <FormDialog
          {...dialog}
          danger
          title={`Leave ${blueprint?.name}?`}
          save="Leave blueprint"
          action={() => api.leaveBlueprint(site.id)}
        >
          <Text size="sm">
            {site.name} keeps all its Wi-Fi and networks as its own, so nothing
            changes on its routers. Later changes of the blueprint do not reach
            it anymore.
          </Text>
        </FormDialog>
      )}
      {typeof asking === "object" && (
        <FormDialog
          {...dialog}
          title={asking.name}
          save="Use the blueprint's"
          action={() => api.follow(site.id, [asking.item])}
        >
          <Text size="sm">
            {asking.id
              ? `Different in this site: ${asking.changed.join(", ")}. If you use the blueprint's, that is lost here, also a password.`
              : "This site left it out. It comes back as it is in the blueprint."}
          </Text>
        </FormDialog>
      )}
    </Section>
  );
}

type DialogProps = Props & { onClose: () => void };

function Copy({ site, sites, act, onSaved, onClose }: DialogProps) {
  const others = sites.filter((s) => s.id !== site.id);
  const [from, setFrom] = useState(String(others[0]?.id));
  return (
    <FormDialog
      title="Copy from another site"
      save="Copy"
      act={act}
      action={() => api.copySettings(site.id, BigInt(from))}
      onClose={onClose}
      onSaved={onSaved}
    >
      <NativeSelect
        label="Site"
        value={from}
        onChange={(e) => setFrom(e.target.value)}
        data={others.map((s) => ({ value: String(s.id), label: s.name }))}
      />
      <Text size="sm">
        {site.name} gets the Wi-Fi, networks and country it does not have yet.
        What it has already, by name, stays as it is, also with another
        password. Fixed addresses are not copied.
      </Text>
      <Text size="sm">
        Networks get an address that no other site has. Later changes are not
        copied, and routers only change when you apply them.
      </Text>
    </FormDialog>
  );
}

function Join({ site, blueprints, act, onSaved, onClose }: DialogProps) {
  const [chosen, setChosen] = useState(String(blueprints[0]?.id));
  return (
    <FormDialog
      title="Use a blueprint"
      save="Use blueprint"
      act={act}
      action={() => api.joinBlueprint(site.id, BigInt(chosen))}
      onClose={onClose}
      onSaved={onSaved}
    >
      <NativeSelect
        label="Blueprint"
        value={chosen}
        onChange={(e) => setChosen(e.target.value)}
        data={blueprints.map((b) => ({ value: String(b.id), label: b.name }))}
      />
      <Text size="sm">
        {site.name} gets the Wi-Fi and networks of the blueprint, and follows
        its changes. What it has already, by name, stays as it is, and you can
        see what is different. Networks get an address that no other site has.
      </Text>
      <Text size="sm">Routers only change when you apply it.</Text>
    </FormDialog>
  );
}
