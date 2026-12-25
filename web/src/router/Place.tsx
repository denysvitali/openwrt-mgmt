import { Alert, Button, Group, List, NativeSelect, Text } from "@mantine/core";
import { IconInfoCircle, IconReplace } from "@tabler/icons-react";
import { type ReactNode, useContext, useState } from "react";
import type { Device, Site } from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "../App";
import * as api from "../api";
import { ago } from "../format";
import { Access, ErrorNotice, FormDialog, nameOf, useLoad } from "../ui";

/** Those whose place a router can take. */
const gone = (device: Device, devices: Device[]) =>
  devices.filter((d) => d.approved && !d.online && d.id !== device.id);

type Props = {
  device: Device;
  devices: Device[];
  act: Act;
  onClose: () => void;
};

/** Takes over the settings of a router that is broken. */
export function Replace({ device, devices, act, onClose }: Props) {
  const { mayEdit } = useContext(Access);
  const known = devices.filter((d) => mayEdit(d.siteId));
  const choices = gone(device, known).map((d) => ({
    value: String(d.id),
    label: `${nameOf(d)} in ${d.site}, seen ${ago(d.secondsSinceSeen)}`,
  }));
  return (
    <Place
      title="Take the place of a router"
      save="Take its place"
      label="Broken router"
      nothing="All other routers are online. Unplug the old one first."
      choices={choices}
      how="replace"
      {...{ device, act, onClose }}
    >
      {nameOf(device)} moves to the site of the old router and gets its role,
      networks, radio settings and the changes made to it here. The old one goes
      to the archive with its history, and cannot connect anymore.
    </Place>
  );
}

export function Move({
  device,
  sites,
  act,
  onClose,
}: Omit<Props, "devices"> & { sites: Site[] }) {
  const choices = sites
    .filter((s) => s.id !== device.siteId)
    .map((s) => ({ value: String(s.id), label: s.name }));
  return (
    <Place
      title="Move to another site"
      save="Move"
      label="Site"
      nothing="There is no other site."
      choices={choices}
      how="move"
      {...{ device, act, onClose }}
    >
      {nameOf(device)} gets the Wi-Fi, networks and fixed addresses of the other
      site instead of those of {device.site}. What was changed on this router
      only stays.
    </Place>
  );
}

function Place({
  title,
  save,
  label,
  nothing,
  choices,
  how,
  device,
  act,
  onClose,
  children,
}: {
  title: string;
  save: string;
  label: string;
  /** Said if there are no choices. */
  nothing: string;
  choices: { value: string; label: string }[];
  how: "replace" | "move";
  device: Device;
  act: Act;
  onClose: () => void;
  children: ReactNode;
}) {
  const [chosen, setChosen] = useState(
    choices.length === 1 ? choices[0]?.value : undefined,
  );
  // What was chosen may be back online by now. Never take another one instead.
  const target = BigInt(choices.find((c) => c.value === chosen)?.value ?? 0);
  const { data, error } = useLoad(
    async () => ({
      target,
      place: target ? await api.newPlace(device.id, how, target) : undefined,
    }),
    [device.id, how, target],
  );
  const place = data?.target === target ? data.place : undefined;
  return (
    <FormDialog
      title={title}
      save={save}
      act={act}
      action={async () => {
        if (!target)
          throw new Error(choices.length === 0 ? nothing : "Choose one first");
        await api.take(device.id, how, target);
      }}
      onClose={onClose}
      onSaved={onClose}
    >
      {choices.length === 0 ? (
        <Text>{nothing}</Text>
      ) : (
        <NativeSelect
          label={label}
          required
          value={target ? String(target) : ""}
          onChange={(e) => setChosen(e.target.value)}
          data={[
            { value: "", label: "Choose one", disabled: true },
            ...choices,
          ]}
        />
      )}
      <Text size="sm">{children}</Text>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {place && (
        <>
          <Points title="Does not fit and gets lost" points={place.lost} />
          <Points
            title="Was set up on the old router itself, and is not on this one"
            points={place.missing}
          />
          <Points title="Keep in mind" points={place.notes} />
        </>
      )}
      <Text size="sm" c="dimmed">
        The router itself only changes once you review and apply it.
      </Text>
    </FormDialog>
  );
}

function Points({ title, points }: { title: string; points: string[] }) {
  if (points.length === 0) return null;
  return (
    <Alert color="orange" icon={<IconInfoCircle size={20} />} title={title}>
      <List size="sm">
        {points.map((point) => (
          <List.Item key={point}>{point}</List.Item>
        ))}
      </List>
    </Alert>
  );
}

/** For new routers, if one of their site is gone. */
export function ReplaceOffer({
  device,
  devices,
  onOpen,
}: Omit<Props, "act" | "onClose"> & { onOpen: () => void }) {
  const old = gone(device, devices).filter((d) => d.siteId === device.siteId);
  if (old.length === 0) return null;
  return (
    <Alert
      className="edits"
      color="brand"
      icon={<IconReplace size={20} />}
      title="Is this router a replacement?"
    >
      <Group justify="space-between" gap="sm">
        <Text size="sm" flex="1 1 240px">
          {old.length === 1 && old[0]
            ? `${nameOf(old[0])} is offline.`
            : `${old.length} routers of this site are offline.`}{" "}
          This one can take over the settings of a router that is broken.
        </Text>
        <Button onClick={onOpen}>Take its place</Button>
      </Group>
    </Alert>
  );
}
