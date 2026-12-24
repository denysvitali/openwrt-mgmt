import { Button, NativeSelect, Text } from "@mantine/core";
import { IconCopy } from "@tabler/icons-react";
import { useState } from "react";
import type { Site } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import { FormDialog, Section } from "./ui";

type Props = {
  site: Site;
  /** All of the organization. */
  sites: Site[];
  act: Act;
  onSaved: () => void;
};

/** What a site gets from others. */
export function Shared(props: Props) {
  const [copying, setCopying] = useState(false);
  if (props.sites.length < 2) return null;
  return (
    <Section
      title="Shared settings"
      about="Take over the Wi-Fi and networks of another site, with their passwords."
      action={
        <Button
          className="edits"
          variant="light"
          style={{ flexShrink: 0 }}
          leftSection={<IconCopy size={18} />}
          onClick={() => setCopying(true)}
        >
          Copy from a site
        </Button>
      }
    >
      {copying && <Copy {...props} onClose={() => setCopying(false)} />}
    </Section>
  );
}

function Copy({
  site,
  sites,
  act,
  onSaved,
  onClose,
}: Props & { onClose: () => void }) {
  const others = sites.filter((s) => s.id !== site.id);
  const [from, setFrom] = useState(String(others[0]?.id));
  return (
    <FormDialog
      title="Copy from another site"
      save="Copy"
      act={act}
      action={() => api.copySettings(site.id, BigInt(from))}
      onClose={onClose}
      onSaved={() => {
        onClose();
        onSaved();
      }}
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
