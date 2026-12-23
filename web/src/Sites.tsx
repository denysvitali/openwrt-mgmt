import {
  Badge,
  Button,
  Card,
  EmptyState,
  Group,
  SimpleGrid,
  Stack,
  Text,
  TextInput,
  ThemeIcon,
  Title,
} from "@mantine/core";
import { IconMapPin, IconPlus } from "@tabler/icons-react";
import { useState } from "react";
import type { Device, Site } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import { needsReview } from "./Review";
import { FormDialog, Header } from "./ui";

export function Sites({
  sites,
  devices,
  act,
  onAddRouter,
}: {
  sites: Site[];
  devices: Device[];
  act: Act;
  onAddRouter: (site: Site) => void;
}) {
  const [adding, setAdding] = useState(false);
  const add = (
    <Button
      className="edits"
      leftSection={<IconPlus size={18} />}
      onClick={() => setAdding(true)}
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
      <SimpleGrid cols={{ base: 1, md: 2, xl: 3 }}>
        {sites.map((site) => (
          <SiteCard
            key={site.id}
            site={site}
            devices={devices.filter((d) => d.siteId === site.id)}
            onAddRouter={onAddRouter}
          />
        ))}
      </SimpleGrid>
      {adding && (
        <AddSite sites={sites} act={act} onClose={() => setAdding(false)} />
      )}
    </>
  );
}

function SiteCard({
  site,
  devices,
  onAddRouter,
}: {
  site: Site;
  devices: Device[];
  onAddRouter: (site: Site) => void;
}) {
  const approved = devices.filter((d) => d.approved);
  const total = approved.length;
  const online = approved.filter((d) => d.online).length;
  const pending = devices.length - total;
  const review = approved.filter(needsReview).length;
  return (
    <Card>
      <Stack gap="md" h="100%">
        <Group wrap="nowrap" gap="sm">
          <ThemeIcon variant="light" size="xl">
            <IconMapPin size={24} />
          </ThemeIcon>
          <div style={{ minWidth: 0 }}>
            <Title order={2} size="h5" lineClamp={1}>
              {site.name}
            </Title>
            <Text size="sm" c="dimmed">
              {total === 0
                ? "No routers yet"
                : `${total} ${total === 1 ? "router" : "routers"}`}
            </Text>
          </div>
        </Group>
        <Group gap="xs">
          {online > 0 && (
            <Badge variant="dot" color="green">
              {online} online
            </Badge>
          )}
          {total > online && (
            <Badge variant="dot" color="red">
              {total - online} offline
            </Badge>
          )}
          {review > 0 && <Badge color="orange">{review} to review</Badge>}
          {pending > 0 && <Badge color="orange">{pending} to approve</Badge>}
        </Group>
        <Group gap="sm" grow mt="auto">
          <Button component="a" href={`#sites/${site.id}`} variant="light">
            Open
          </Button>
          <Button
            className="edits"
            variant="default"
            aria-label={`Add router to ${site.name}`}
            onClick={() => onAddRouter(site)}
          >
            Add router
          </Button>
        </Group>
      </Stack>
    </Card>
  );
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
