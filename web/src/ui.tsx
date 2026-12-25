import {
  ActionIcon,
  Alert,
  Box,
  Button,
  Card,
  Chip,
  CopyButton,
  Drawer,
  EmptyState,
  Group,
  Code as Inline,
  Modal,
  NativeSelect,
  Progress,
  SimpleGrid,
  type SimpleGridProps,
  Stack,
  Text,
  TextInput,
  Title,
  VisuallyHidden,
} from "@mantine/core";
import { useMediaQuery } from "@mantine/hooks";
import {
  IconAlertTriangle,
  IconArrowDown,
  IconArrowsSort,
  IconArrowUp,
  IconCheck,
  IconChevronLeft,
  IconCopy,
  IconSearch,
  IconTrash,
} from "@tabler/icons-react";
import {
  type CSSProperties,
  createContext,
  Fragment,
  type ReactNode,
  type SubmitEvent,
  useCallback,
  useContext,
  useEffect,
  useRef,
  useState,
} from "react";
import type { Device, Site } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import { announce } from "./announce";
import { useBackButton } from "./back";
import { holdFocus, openerOf } from "./focus";
import { type Sortable, sorted } from "./sort";
import { setParams, useView } from "./view";

/** Mantine's breakpoint `sm`, from which the navigation is on the side. */
export const useIsMobile = () =>
  useMediaQuery("(max-width: 48em)", undefined, {
    getInitialValueInEffect: false,
  });

export function ErrorNotice({ children }: { children: ReactNode }) {
  return (
    <Alert color="red" role="alert" icon={<IconAlertTriangle size={20} />}>
      {children}
    </Alert>
  );
}

/** Open while it is rendered: a panel at the side, or a modal in the middle. */
export function Dialog({
  title,
  kind,
  onClose,
  children,
}: {
  title: string;
  kind: "side" | "question" | "wide";
  onClose: () => void;
  children: ReactNode;
}) {
  const mobile = useIsMobile();
  useBackButton(onClose);
  // Mantine only gives the focus back if a dialog closes before it goes away.
  const [opener] = useState(() => openerOf(document.activeElement));
  useEffect(
    () => () => {
      if (opener instanceof HTMLElement && opener.isConnected)
        opener.focus({ preventScroll: true });
    },
    [opener],
  );
  const common = { opened: true, onClose, returnFocus: false };
  const content = <Stack gap="md">{children}</Stack>;
  const parts = (Parts: typeof Drawer | typeof Modal) => (
    <>
      {/* What is behind it can still be read. */}
      <Parts.Overlay backgroundOpacity={0.35} />
      <Parts.Content onFocusCapture={holdFocus}>
        <Parts.Header>
          <Parts.Title>
            <Text span fw={600} size="lg">
              {title}
            </Text>
          </Parts.Title>
          <Parts.CloseButton aria-label="Close" />
        </Parts.Header>
        {kind === "question" ? (
          <Parts.Body>{content}</Parts.Body>
        ) : (
          // With Mantine's body, screen readers read all of it when it opens.
          <Box className="dialog-body">{content}</Box>
        )}
      </Parts.Content>
    </>
  );
  if (kind === "side" || (mobile && kind === "wide"))
    return (
      <Drawer.Root {...common} position="right" size={mobile ? "100%" : 420}>
        {parts(Drawer)}
      </Drawer.Root>
    );
  return (
    <Modal.Root {...common} centered size={kind === "wide" ? 840 : "md"}>
      {parts(Modal)}
    </Modal.Root>
  );
}

/** The buttons at the end of a dialog. */
export const Actions = ({ children }: { children: ReactNode }) => (
  <Group className="form-actions" justify="flex-end" gap="sm">
    {children}
  </Group>
);

/** What is in the fields of a form. Tags are in a hidden one. */
const contents = (form: HTMLFormElement | null) =>
  JSON.stringify(
    [...(form?.querySelectorAll("input, select, textarea") ?? [])].map(
      (field) =>
        field instanceof HTMLInputElement &&
        ["checkbox", "radio"].includes(field.type)
          ? field.checked
          : (field as HTMLInputElement).value,
    ),
  );

/** A dialog that changes something, or asks before it does. */
export function FormDialog({
  title,
  save = "Save",
  danger,
  act,
  action,
  onClose,
  onSaved,
  remove,
  children,
}: {
  title: string;
  save?: string;
  danger?: boolean;
  act: Act;
  action: () => Promise<unknown>;
  onClose: () => void;
  onSaved: () => void;
  remove?: { label?: string; action: () => Promise<unknown> };
  children: ReactNode;
}) {
  const removal = remove?.label ?? "Remove";
  const { busy, error, run } = useAction();
  const form = useRef<HTMLFormElement>(null);
  const before = useRef("");
  const onForm = useCallback((element: HTMLFormElement | null) => {
    form.current = element;
    if (element) before.current = contents(element);
  }, []);
  const [asking, setAsking] = useState(false);
  const left = useRef<Element>(null);
  function close() {
    if (busy) return;
    if (contents(form.current) === before.current) return onClose();
    if (!asking) left.current = document.activeElement;
    setAsking(true);
  }
  function keepEditing() {
    setAsking(false);
    if (left.current instanceof HTMLElement) left.current.focus();
  }
  const perform = async (what: () => Promise<unknown>, name: string) => {
    if (!(await run(() => act(what)))) return;
    announce(`Done: ${name}`);
    onSaved();
  };
  return (
    <Dialog title={title} kind={danger ? "question" : "side"} onClose={close}>
      <form
        ref={onForm}
        onSubmit={(event: SubmitEvent) => {
          event.preventDefault();
          setAsking(false);
          perform(action, save);
        }}
      >
        <Stack gap="md">
          {children}
          {error && <ErrorNotice>{error}</ErrorNotice>}
          {asking ? (
            // The key keeps React from turning "Keep editing" into the button
            // that saves, which the browser would then still press.
            <Actions key="asking">
              <Text role="alert" size="sm" fw={600} w="100%">
                Discard changes?
              </Text>
              <Button variant="default" onClick={onClose}>
                Discard
              </Button>
              <Button autoFocus onClick={keepEditing}>
                Keep editing
              </Button>
            </Actions>
          ) : (
            <Actions key="saving">
              {remove && (
                <Button
                  variant="subtle"
                  color="red"
                  mr="auto"
                  px="xs"
                  leftSection={<IconTrash size={18} />}
                  disabled={busy}
                  onClick={() => perform(remove.action, removal)}
                >
                  {removal}
                </Button>
              )}
              <Button variant="default" disabled={busy} onClick={onClose}>
                Cancel
              </Button>
              <Button
                type="submit"
                color={danger ? "red" : undefined}
                loading={busy}
              >
                {save}
              </Button>
            </Actions>
          )}
        </Stack>
      </form>
    </Dialog>
  );
}

/** Tracks one action at a time, so its error shows up next to its button. */
export function useAction() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const running = useRef(false);
  /** False if it failed, or if another one is still running. */
  async function run(action: () => Promise<unknown>) {
    if (running.current) return false;
    const button = document.activeElement;
    running.current = true;
    setBusy(true);
    setError("");
    try {
      await action();
      return true;
    } catch (e) {
      setError((e as Error).message);
      return false;
    } finally {
      running.current = false;
      setBusy(false);
      // Browsers take the focus from a button that is disabled meanwhile.
      setTimeout(() => {
        if (
          document.activeElement === document.body &&
          button instanceof HTMLElement
        )
          button.focus({ preventScroll: true });
      });
    }
  }
  return { busy, error, run };
}

export const nameOf = (device: Device) =>
  device.hostname.trim() || "Unnamed router";

/** Groups of four are easier to compare. Copies without the gaps. */
export function Key({ value, id }: { value: string; id?: string }) {
  return (
    <Inline className="key" id={id}>
      {value.match(/.{1,4}/g)?.map((group, i) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: groups can repeat
        <span key={i}>{group}</span>
      ))}
    </Inline>
  );
}

/**
 * Loads something now, when `deps` change and on demand. The last answer stays
 * while the next one is on its way, unless it is about something else.
 */
export function useLoad<T>(load: () => Promise<T>, deps: unknown[]) {
  const [state, setState] = useState<{ data?: T; error: string }>({
    error: "",
  });
  const [again, setAgain] = useState(0);
  // biome-ignore lint/correctness/useExhaustiveDependencies: the caller names what matters
  useEffect(() => {
    let current = true;
    load().then(
      (data) => current && setState({ data, error: "" }),
      (e: Error) =>
        current && setState((old) => ({ data: old.data, error: e.message })),
    );
    return () => {
      current = false;
    };
  }, [...deps, again]);
  return { ...state, reload: () => setAgain((n) => n + 1) };
}

/** Commands to copy. */
export function Code({ label, text }: { label: string; text: string }) {
  return (
    <Card padding={0} radius="md" bg="var(--soft)">
      <Group justify="space-between" pl="md" pr={6} py={4}>
        <Text size="sm" c="dimmed">
          {label}
        </Text>
        <CopyButton value={text} timeout={2500}>
          {({ copied, copy }) => (
            <Button
              variant="subtle"
              size="compact-sm"
              aria-label={`Copy ${label}`}
              leftSection={
                copied ? <IconCheck size={16} /> : <IconCopy size={16} />
              }
              onClick={() => {
                copy();
                announce("Copied");
              }}
            >
              {copied ? "Copied" : "Copy"}
            </Button>
          )}
        </CopyButton>
      </Group>
      {/* Safari's keyboard does not get into what scrolls otherwise. */}
      <section aria-label={label}>
        {/* biome-ignore lint/a11y/noNoninteractiveTabindex: see above */}
        <pre className="code" tabIndex={0}>
          {text}
        </pre>
      </section>
    </Card>
  );
}

/** The top of a page. */
export function Header({
  title,
  about,
  back,
  children,
}: {
  title: ReactNode;
  about?: ReactNode;
  back?: { href: string; label: string };
  children?: ReactNode;
}) {
  return (
    <Group
      className="page-head"
      justify="space-between"
      align={about || back ? "flex-start" : "center"}
      gap="sm"
      wrap="nowrap"
    >
      <div style={{ minWidth: 0 }}>
        {back && (
          <Text
            component="a"
            href={back.href}
            size="sm"
            c="dimmed"
            className="back"
          >
            <IconChevronLeft size={16} />
            {back.label}
          </Text>
        )}
        <Title order={1} size="xl">
          {title}
        </Title>
        {about && (
          <Text component="div" c="dimmed" size="sm">
            {about}
          </Text>
        )}
      </div>
      {children}
    </Group>
  );
}

/** A card with a title. */
export function Section({
  title,
  about,
  action,
  children,
}: {
  title: ReactNode;
  about?: ReactNode;
  action?: ReactNode;
  children?: ReactNode;
}) {
  return (
    <Card component="section" className="section">
      <Stack gap="sm">
        <div>
          <Group className="section-head" justify="space-between" gap="xs">
            <Title order={2} size="md" flex="1 1 120px">
              {title}
            </Title>
            {action}
          </Group>
          {about && (
            <Text c="dimmed" size="sm" maw={720}>
              {about}
            </Text>
          )}
        </div>
        {children}
      </Stack>
    </Card>
  );
}

export type Column<T> = {
  title: string;
  cell: (item: T) => ReactNode;
  /** Left out on small screens, unless the list is sorted by it. */
  minor?: boolean | ((item: T) => boolean);
  /** The value says what it is, so small screens leave out the title. */
  plain?: boolean;
  /** Lets people sort by this. */
  by?: (item: T) => Sortable;
  /** The highest first. */
  descending?: boolean;
};

/** Browsers forget what a table is once CSS turns it into something else. */
const role = (role: string) => ({ role });

/** With fewer items, finding one is easy, and controls are only in the way. */
const MANY = 6;

/** More rows make the page slow, as it changes every few seconds. */
const ROWS = 100;

/**
 * A table that turns into a list on small screens. What it is sorted by is in
 * the URL, so only one list of a page can have columns to sort by.
 */
export function List<T>({
  items,
  id,
  title,
  name,
  icon,
  badge,
  columns = [],
  actions,
  href,
  onShow,
  onOpen,
  removed,
  order,
  group,
  loadMore,
}: {
  items: T[];
  id: (item: T) => string | bigint | number;
  /** Of the first column. */
  title: string;
  name: (item: T) => string;
  icon?: (item: T) => ReactNode;
  /** Next to the name. */
  badge?: (item: T) => ReactNode;
  columns?: Column<T>[];
  actions?: (item: T) => ReactNode;
  /** Where a row leads. */
  href?: (item: T) => string;
  /** Tells more about the item, also to viewers. */
  onShow?: (item: T) => void;
  /** Edits the item, unless this is undefined for it. */
  onOpen?: (item: T) => (() => void) | undefined;
  removed?: (item: T) => boolean;
  /** What the order of `items` is called, if people can choose another one. */
  order?: string;
  /** Items with the same one are next to each other, below it. */
  group?: (item: T) => string;
  /** Gets the next items, unless these are all. */
  loadMore?: () => void;
}) {
  const canEdit = useContext(CanEdit);
  const [rows, setRows] = useState(ROWS);
  const chosen = useView().params.get("sort") ?? "";
  if (items.length === 0) return null;
  const sortable = order
    ? [{ title, by: name, descending: false }, ...columns.filter((c) => c.by)]
    : [];
  // A minus turns it around.
  const sort = sortable.find((c) => c.title === chosen.replace(/^-/, ""));
  const reversed = chosen.startsWith("-");
  const descending = !!sort?.descending !== reversed;
  const all = sort?.by ? sorted(items, sort.by, descending) : items;
  const heading = (title: string) => {
    if (!sortable.some((c) => c.title === title))
      return <th key={title}>{title}</th>;
    const active = sort?.title === title;
    const next = !active ? title : reversed ? "" : `-${title}`;
    const Arrow = descending ? IconArrowDown : IconArrowUp;
    return (
      <th
        key={title}
        aria-sort={
          active ? (descending ? "descending" : "ascending") : undefined
        }
      >
        <button
          type="button"
          className="list-heading"
          onClick={() => setParams({ sort: next })}
        >
          {title}
          {active && <Arrow size={14} />}
        </button>
      </th>
    );
  };
  return (
    <div className="list-box">
      {sortable.length > 0 && (items.length >= MANY || sort) && (
        // Where the list has no headings.
        <NativeSelect
          className="list-sort"
          variant="unstyled"
          aria-label="Sort by"
          leftSection={<IconArrowsSort size={16} />}
          value={sort ? chosen : ""}
          onChange={(event) => setParams({ sort: event.target.value })}
          data={[
            { value: "", label: order ?? "" },
            ...sortable.map(({ title }) => ({ value: title, label: title })),
            ...(sort && reversed
              ? [{ value: chosen, label: `${sort.title}, reversed` }]
              : []),
          ]}
        />
      )}
      <table className="list" {...role("table")}>
        <thead {...role("rowgroup")}>
          <tr {...role("row")}>
            {heading(title)}
            {columns.map((c) => heading(c.title))}
            {actions && (
              <th>
                <VisuallyHidden>Actions</VisuallyHidden>
              </th>
            )}
          </tr>
        </thead>
        <tbody {...role("rowgroup")}>
          {all.slice(0, rows).map((item, i) => {
            const text = name(item);
            const show = onShow && (() => onShow(item));
            const open = show ?? (canEdit ? onOpen?.(item) : undefined);
            return (
              <Fragment key={id(item)}>
                {group &&
                  group(item) !== (i ? group(all[i - 1] as T) : undefined) && (
                    <tr className="list-group" {...role("row")}>
                      <th
                        {...role("rowheader")}
                        scope="rowgroup"
                        colSpan={columns.length + (actions ? 2 : 1)}
                      >
                        {group(item)}
                      </th>
                    </tr>
                  )}
                {/* The name does the same for keyboards and screen readers. */}
                <tr
                  {...role("row")}
                  data-removed={removed?.(item) || undefined}
                  data-open={href || open ? true : undefined}
                  onClick={(event) => {
                    // Links and buttons in it do their own thing.
                    if (
                      (event.target as Element).closest(
                        "a, button, label, input",
                      )
                    )
                      return;
                    if (href) location.hash = href(item);
                    else open?.();
                  }}
                >
                  <td className="list-name" {...role("rowheader")}>
                    <div>
                      <div className="list-title">
                        {icon && (
                          <span className="list-icon">{icon(item)}</span>
                        )}
                        {href ? (
                          <a href={href(item)}>{text}</a>
                        ) : open ? (
                          <button
                            type="button"
                            aria-label={show ? undefined : `Edit ${text}`}
                            onClick={open}
                          >
                            {text}
                          </button>
                        ) : (
                          <span className="list-text">{text}</span>
                        )}
                      </div>
                      {badge?.(item)}
                    </div>
                  </td>
                  {columns.map((c) => (
                    <td
                      {...role("cell")}
                      key={c.title}
                      data-label={c.title}
                      data-plain={c.plain}
                      data-minor={
                        ((typeof c.minor === "function"
                          ? c.minor(item)
                          : c.minor) &&
                          c.title !== sort?.title) ||
                        undefined
                      }
                    >
                      {c.cell(item)}
                    </td>
                  ))}
                  {actions && (
                    <td className="list-actions" {...role("cell")}>
                      <div>{actions(item)}</div>
                    </td>
                  )}
                </tr>
              </Fragment>
            );
          })}
        </tbody>
      </table>
      {(all.length > rows || loadMore) && (
        <Group justify="center" p="sm">
          {!loadMore && (
            <Text size="sm" c="dimmed">
              {rows} of {all.length}
            </Text>
          )}
          <Button
            variant="default"
            size="xs"
            onClick={() => {
              setRows(rows + ROWS);
              if (all.length < rows + ROWS) loadMore?.();
            }}
          >
            Show more
          </Button>
        </Group>
      )}
    </div>
  );
}

export type Filter<T> = { label: string; test: (item: T) => boolean };

/** Chooses which items a list shows, and says how many that would be. */
export function Filters<T>({
  filters,
  items,
  chosen,
  onChange,
}: {
  /** The first one is for all items. */
  filters: Filter<T>[];
  items: T[];
  chosen: Filter<T>;
  onChange: (filter: Filter<T>) => void;
}) {
  return (
    <Chip.Group
      value={chosen.label}
      onChange={(label) => {
        const filter = filters.find((f) => f.label === label);
        if (filter) onChange(filter);
      }}
    >
      <Group gap={4} className="filters" role="radiogroup" aria-label="Show">
        {filters.map((filter, i) => {
          const count = items.filter(filter.test).length;
          // The rest would only be noise.
          if ((!count || count === items.length) && i > 0 && filter !== chosen)
            return null;
          return (
            <Chip
              key={filter.label}
              value={filter.label}
              size="sm"
              variant="light"
            >
              {filter.label} <span className="number">{count}</span>
            </Chip>
          );
        })}
      </Group>
    </Chip.Group>
  );
}

/** What a page with a long list shows of it. All of it is in the URL. */
export function useFilters<T>(filters: Filter<T>[]) {
  const { params } = useView();
  return {
    filter:
      filters.find((f) => f.label === params.get("filter")) ??
      (filters[0] as Filter<T>),
    search: params.get("search") ?? "",
    site: params.get("site") ?? "",
  };
}

/** Finds something in a long list. */
export function Toolbar<T>({
  what,
  by,
  sites,
  filters,
  items,
}: {
  /** What is in the list, such as "routers". */
  what: string;
  /** What the search looks at. */
  by: string;
  sites: Site[];
  filters: Filter<T>[];
  /** Before the filter, to count them. */
  items: T[];
}) {
  const { filter, search, site } = useFilters(filters);
  const isUsed = search || site || filter !== filters[0];
  if (!isUsed && items.length < MANY) return null;
  return (
    <div className="toolbar">
      <TextInput
        type="search"
        leftSection={<IconSearch size={18} />}
        aria-label={`Search by ${by}`}
        placeholder={`Search ${what}`}
        value={search}
        onChange={(event) => setParams({ search: event.target.value })}
      />
      {sites.length > 1 && (
        <NativeSelect
          aria-label="Site"
          value={sites.some((s) => String(s.id) === site) ? site : ""}
          onChange={(event) => setParams({ site: event.target.value })}
          data={[
            { value: "", label: "All sites" },
            ...sites.map((s) => ({ value: String(s.id), label: s.name })),
          ]}
        />
      )}
      <div className="toolbar-filters">
        <Filters
          filters={filters}
          items={items}
          chosen={filter}
          onChange={({ label }) =>
            setParams({ filter: label === filters[0]?.label ? "" : label })
          }
        />
      </div>
    </div>
  );
}

/** In place of a list, if its toolbar leaves nothing of it. */
export const NoMatches = ({ what }: { what: string }) => (
  <Card>
    <EmptyState icon={<IconSearch />} title={`No matching ${what}`}>
      <EmptyState.Actions>
        <Button
          variant="default"
          onClick={() => {
            setParams({ filter: "", search: "", site: "" });
            // This button goes away.
            document.querySelector<HTMLInputElement>(".toolbar input")?.focus();
          }}
        >
          Clear filters
        </Button>
      </EmptyState.Actions>
    </EmptyState>
  </Card>
);

/** Whether the user may change what the page is about. The server checks it too. */
export const CanEdit = createContext(false);

/** For lists, which can be about sites with another role each. */
export const Access = createContext({
  /** Knows the whole organization, and not only some of its sites. */
  whole: false,
  mayEdit: (_site: bigint): boolean => false,
});

/** A colored dot and what it means. */
export const Status = ({
  color,
  children,
}: {
  color: string;
  children: ReactNode;
}) => (
  <span
    className="status"
    style={{ "--color": `var(--mantine-color-${color}-6)` } as CSSProperties}
  >
    {children}
  </span>
);

/** What is known about something. Leaves out what is not. */
export const Facts = ({
  facts,
  cols = { base: 2, md: 3 },
}: {
  facts: [string, ReactNode][];
  cols?: SimpleGridProps["cols"];
}) => (
  <SimpleGrid component="dl" cols={cols} m={0} spacing="md">
    {facts
      .filter(([, value]) => value)
      .map(([label, value]) => (
        <div key={label}>
          <Text component="dt" size="xs" c="dimmed">
            {label}
          </Text>
          <Text component="dd" size="sm" fw={500} m={0}>
            {value}
          </Text>
        </div>
      ))}
  </SimpleGrid>
);

/** Numbers next to each other. */
export const Stats = ({ children }: { children: ReactNode }) => (
  <Card className="stats" padding={0}>
    {children}
  </Card>
);

export function Stat({
  label,
  value,
  about,
  share,
}: {
  label: string;
  value: ReactNode;
  about?: ReactNode;
  /** From 0 to 1, for things that can run out. */
  share?: number;
}) {
  return (
    <div>
      <Text size="xs" c="dimmed">
        {label}
      </Text>
      <Group gap="0 6px" align="baseline">
        <Text fz={20} fw={600} lh={1.4} className="number">
          {value}
        </Text>
        {about && (
          <Text size="xs" c="dimmed">
            {about}
          </Text>
        )}
      </Group>
      {share !== undefined && <Share value={share} />}
    </div>
  );
}

/**
 * Turns to a warning color when there is little left. The number is next to it,
 * so screen readers do not need it again.
 */
export const Share = ({ value }: { value: number }) => (
  <Progress.Root size={4} mt={4} aria-hidden>
    <Progress.Section
      withAria={false}
      value={value * 100}
      color={value > 0.9 ? "red" : value > 0.75 ? "orange" : "brand"}
    />
  </Progress.Root>
);

/** Traffic both ways. A line may only end between the two. */
export const DownUp = ({ down, up }: { down: string; up: string }) => (
  <>
    <Way arrow="↓" name="Down" value={down} />{" "}
    <Way arrow="↑" name="Up" value={up} />
  </>
);

/** Screen readers have no good name for the arrow. */
export const Way = ({
  arrow,
  name,
  value,
}: {
  arrow: string;
  name: string;
  value: string;
}) => (
  <span style={{ whiteSpace: "nowrap" }}>
    <span aria-hidden>{arrow}</span>
    <VisuallyHidden>{name}</VisuallyHidden> {value}
  </span>
);

/** An icon that says what it does to a screen reader and on hover. */
export function IconButton({
  label,
  onClick,
  disabled,
  children,
}: {
  label: string;
  onClick: () => void;
  disabled?: boolean;
  children: ReactNode;
}) {
  return (
    <ActionIcon
      className="edits"
      variant="subtle"
      color="gray"
      size="lg"
      aria-label={label}
      title={label}
      disabled={disabled}
      onClick={onClick}
    >
      {children}
    </ActionIcon>
  );
}
