import {
  Combobox,
  Group,
  Text,
  TextInput,
  useCombobox,
  VisuallyHidden,
} from "@mantine/core";
import {
  IconDevices,
  IconMapPin,
  IconRouter,
  IconSearch,
  IconTemplate,
} from "@tabler/icons-react";
import { type ReactNode, useEffect, useState } from "react";
import type { Overview } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import { matches as matchesClient, label as nameOfClient } from "./Clients";
import { matches as matchesRouter, RouterIcon } from "./Devices";
import { Dialog, ErrorNotice, nameOf, useLoad } from "./ui";

/** Of routers and clients, before a link to all of them. */
const MOST = 6;

type Result = { href: string; name: string; about?: string; icon: ReactNode };
type Results = { title: string; found: Result[]; all: string };

/** Finds everything that has a page or a place in a list. */
export function Search({
  overview: { devices, archived, sites, blueprints },
  pages,
  onClose,
}: {
  overview: Overview;
  pages: Result[];
  onClose: () => void;
}) {
  const [text, setText] = useState("");
  const { data, error } = useLoad(api.clients, []);
  const combobox = useCombobox({ opened: true, onDropdownClose: onClose });
  const { selectFirstOption } = combobox;
  // biome-ignore lint/correctness/useExhaustiveDependencies: with other results
  useEffect(() => {
    selectFirstOption();
  }, [text, data, selectFirstOption]);

  const search = text.trim();
  const has = ({ name }: { name: string }) =>
    name.toLowerCase().includes(search.toLowerCase());
  const siteOf = (id: bigint) => sites.find((s) => s.id === id)?.name;
  const inList = (page: string) =>
    `#${page}?${new URLSearchParams({ search })}`;

  const groups: Results[] = [
    { title: "Pages", found: pages.filter(has), all: "" },
  ];
  if (search)
    groups.push(
      {
        title: "Routers",
        found: devices
          .filter((d) => matchesRouter(d, search))
          .map((d) => ({
            // Those that wait for approval have no page yet.
            href: d.approved ? `#routers/${d.id}` : "#routers",
            name: nameOf(d),
            about: d.approved ? d.site : `${d.site}, waits for approval`,
            icon: <RouterIcon device={d} size={18} />,
          })),
        all: inList("routers"),
      },
      {
        title: "Clients",
        found: (data?.clients ?? [])
          .filter((c) => matchesClient(c, search))
          .map((c) => ({
            href: `#clients?${new URLSearchParams({ search: c.mac })}`,
            name: nameOfClient(c),
            about: [siteOf(c.siteId), c.addresses[0], c.mac]
              .filter((part) => part && part !== nameOfClient(c))
              .join(", "),
            icon: <IconDevices size={18} />,
          })),
        all: inList("clients"),
      },
      {
        title: "Sites",
        found: sites.filter(has).map((s) => ({
          href: `#sites/${s.id}`,
          name: s.name,
          icon: <IconMapPin size={18} />,
        })),
        all: "",
      },
      {
        title: "Replaced routers",
        found: archived
          .map((d) => ({ ...d, name: d.hostname || "Unnamed router" }))
          .filter(has)
          .map((d) => ({
            href: `#routers/${d.id}`,
            name: d.name,
            about: siteOf(d.siteId),
            icon: <IconRouter size={18} stroke={1.6} />,
          })),
        all: "",
      },
      {
        title: "Blueprints",
        found: blueprints.filter(has).map((b) => ({
          href: `#blueprints/${b.id}`,
          name: b.name,
          icon: <IconTemplate size={18} />,
        })),
        all: "",
      },
    );
  const shown = groups.filter((g) => g.found.length > 0);
  const count = shown.reduce((n, g) => n + g.found.length, 0);

  return (
    <Dialog title="Search" kind="wide" onClose={onClose}>
      <Combobox
        store={combobox}
        onOptionSubmit={(href) => {
          const before = location.hash;
          location.hash = href;
          // Another view closes every dialog.
          if (location.hash === before) onClose();
        }}
      >
        <Combobox.EventsTarget withExpandedAttribute>
          <TextInput
            type="search"
            data-autofocus
            leftSection={<IconSearch size={18} />}
            aria-label="Search"
            placeholder="Routers, clients, addresses, sites, pages"
            value={text}
            onChange={(event) => setText(event.target.value)}
          />
        </Combobox.EventsTarget>
        {error && <ErrorNotice>{`Clients are missing: ${error}`}</ErrorNotice>}
        <VisuallyHidden role="status">
          {search && data && `${count} found`}
        </VisuallyHidden>
        {/* As high as it gets, so that nothing jumps while typing. */}
        <Combobox.Options
          h="min(26rem, 55dvh)"
          style={{ overflowY: "auto" }}
          aria-label="Results"
        >
          {shown.map(({ title, found, all }) => {
            const some = all ? found.slice(0, MOST) : found;
            return (
              <Combobox.Group key={title} label={title}>
                {some.map(({ href, name, about, icon }, i) => (
                  // Several routers that wait lead to the same list.
                  // biome-ignore lint/suspicious/noArrayIndexKey: see above
                  <Combobox.Option key={`${href} ${i}`} value={href}>
                    <Group gap="sm" wrap="nowrap">
                      {icon}
                      <div style={{ minWidth: 0 }}>
                        <Text size="sm">{name}</Text>
                        {about && (
                          <Text size="xs" opacity={0.8}>
                            {about}
                          </Text>
                        )}
                      </div>
                    </Group>
                  </Combobox.Option>
                ))}
                {found.length > some.length && (
                  <Combobox.Option value={all}>
                    Show all {found.length}
                  </Combobox.Option>
                )}
              </Combobox.Group>
            );
          })}
          {shown.length === 0 && (data || error) && (
            <Combobox.Empty>Nothing found</Combobox.Empty>
          )}
        </Combobox.Options>
      </Combobox>
    </Dialog>
  );
}
