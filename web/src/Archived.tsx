import { create } from "@bufbuild/protobuf";
import { Anchor, Button, Text } from "@mantine/core";
import { IconTrash } from "@tabler/icons-react";
import { useState } from "react";
import {
  type ArchivedDevice,
  type Device,
  DeviceSchema,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import { Events } from "./Events";
import { day } from "./format";
import { Outages } from "./Outages";
import { FormDialog, Header, List, nameOf, Section } from "./ui";

const label = (router: ArchivedDevice) =>
  router.hostname.trim() || "Unnamed router";

/** Routers of a site that others took the place of. */
export function Archive({
  routers,
  devices,
}: {
  routers: ArchivedDevice[];
  devices: Device[];
}) {
  if (routers.length === 0) return null;
  return (
    <Section
      title="Replaced routers"
      about="Only their history is left. They cannot connect."
    >
      <List
        items={routers}
        id={(r) => r.id}
        title="Name"
        name={label}
        href={(r) => `#routers/${r.id}`}
        columns={[
          { title: "Model", plain: true, cell: (r) => r.model },
          { title: "Replaced", cell: (r) => day(r.archivedAt) },
          {
            title: "By",
            cell: (r) => {
              const by = devices.find((d) => d.id === r.replacedBy);
              return by ? nameOf(by) : "";
            },
          },
        ]}
      />
    </Section>
  );
}

/** What is known about a router that was replaced. */
export function Archived({
  router,
  devices,
  loadedAt,
  act,
}: {
  router: ArchivedDevice;
  devices: Device[];
  loadedAt?: Date;
  act: Act;
}) {
  const [removing, setRemoving] = useState(false);
  const by = devices.find((d) => d.id === router.replacedBy);
  const { id, hostname } = router;
  return (
    <>
      <Header
        title={label(router)}
        back={{ href: `#sites/${router.siteId}`, label: "Site" }}
        about={
          <>
            {router.model || "Unknown model"}, replaced on{" "}
            {day(router.archivedAt)}
            {by && (
              <>
                {" by "}
                <Anchor href={`#routers/${by.id}`} size="sm">
                  {nameOf(by)}
                </Anchor>
              </>
            )}
          </>
        }
      >
        <Button
          variant="default"
          className="edits"
          style={{ flexShrink: 0 }}
          leftSection={<IconTrash size={18} />}
          onClick={() => setRemoving(true)}
        >
          Remove
        </Button>
      </Header>
      <Outages
        of={`devices/${id}`}
        devices={[create(DeviceSchema, { id, hostname })]}
        loadedAt={loadedAt}
      />
      <Events of={`devices/${id}`} loadedAt={loadedAt} />
      {removing && (
        <FormDialog
          title="Remove router?"
          save="Remove router"
          danger
          act={act}
          action={async () => {
            await api.remove(id);
            location.hash = `#sites/${router.siteId}`;
          }}
          onClose={() => setRemoving(false)}
          onSaved={() => setRemoving(false)}
        >
          <Text>
            This deletes when {label(router)} was away and what it measured.
            After that, it could be added again.
          </Text>
        </FormDialog>
      )}
    </>
  );
}
