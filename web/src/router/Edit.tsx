import {
  Badge,
  Button,
  Fieldset,
  Group,
  NativeSelect,
  PasswordInput,
  Stack,
  Switch,
  TagsInput,
  Text,
  TextInput,
} from "@mantine/core";
import {
  IconArrowBackUp,
  IconChevronDown,
  IconMapPin,
  IconPencil,
  IconPlus,
} from "@tabler/icons-react";
import {
  Fragment,
  type ReactNode,
  useContext,
  useEffect,
  useRef,
  useState,
} from "react";
import type {
  Device,
  DeviceDetail,
} from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { DeviceSettings } from "../../gen/openwrt_mgmt/settings/v1/settings_pb";
import type { Act } from "../App";
import * as api from "../api";
import {
  CanEdit,
  type Column,
  ErrorNotice,
  FormDialog,
  IconButton,
  List,
  Section,
  Status,
  useAction,
} from "../ui";
import {
  type Change,
  change,
  type Entry,
  entries,
  isOn,
  newEntry,
  one,
  remove,
  same,
  undo,
  type Values,
} from "./config";

/** What all tabs of a router get. */
export type TabProps = { device: Device; detail: DeviceDetail; act: Act };

/** Changes what is saved now, which may be newer than what is on the screen. */
export async function save(
  device: bigint,
  change: (settings: DeviceSettings) => DeviceSettings,
) {
  const { settings } = await api.device(device);
  if (!settings) throw new Error("The settings of this router are missing");
  await api.saveDevice(device, change(settings));
}

type Choice = { value: string; label: string };

export type Field = {
  /** The UCI option. */
  name: string;
  label: string;
  help?: string;
  placeholder?: string;
  required?: boolean;
  /** Few people need it. Below the others, on demand unless it is set. */
  rare?: boolean;
  /** The heading above it and those that follow with the same one. */
  group?: string;
  /** Whether it matters with these values. It is always shown if it is set. */
  when?: (values: Values) => boolean;
} & (
  | { kind?: "text" | "number" | "password" }
  | { kind: "list"; suggestions?: string[] }
  | {
      kind: "select";
      choices: Choice[];
      /** Other options that follow from this one. */
      also?: (value: string) => Values;
    }
  /** `on` is what the router does without the option. `not` turns it around. */
  | { kind: "switch"; on?: boolean; not?: boolean }
);

const words = (values: string[] = []) =>
  values.flatMap((v) => v.split(/\s+/)).filter((v) => v);

function Input({
  field,
  values,
  hidden,
  set,
}: {
  field: Field;
  values: Values;
  hidden: boolean;
  set: (values: Values) => void;
}) {
  const { name, label, help, placeholder, required } = field;
  const text = values[name]?.join(" ") ?? "";
  const common = { label, description: help, placeholder, required };
  const setText = (value: string) => set({ [name]: value ? [value] : [] });
  if (field.kind === "switch")
    return (
      <Switch
        labelPosition="left"
        label={label}
        description={help}
        checked={isOn(text, field.on ?? false) !== (field.not ?? false)}
        onChange={(e) =>
          setText(e.target.checked !== (field.not ?? false) ? "1" : "0")
        }
      />
    );
  if (field.kind === "list")
    return (
      <TagsInput
        {...common}
        placeholder={values[name]?.length ? undefined : placeholder}
        data={field.suggestions}
        splitChars={[",", " "]}
        value={words(values[name])}
        onChange={(value) => set({ [name]: value })}
      />
    );
  if (field.kind === "select") {
    const { choices, also } = field;
    const known = choices.some((c) => c.value === text);
    return (
      <NativeSelect
        {...common}
        value={text}
        onChange={(e) => {
          const { value } = e.target;
          set({ [name]: value ? [value] : [], ...also?.(value) });
        }}
        data={
          known ? choices : [{ value: text, label: text || "–" }, ...choices]
        }
      />
    );
  }
  if (field.kind === "password")
    return (
      <PasswordInput
        {...common}
        autoComplete="new-password"
        placeholder={hidden ? "Unchanged" : placeholder}
        required={required && !hidden}
        value={text}
        onChange={(e) => setText(e.target.value)}
      />
    );
  return (
    <TextInput
      {...common}
      type={field.kind}
      autoComplete="off"
      spellCheck={false}
      value={text}
      onChange={(e) => setText(e.target.value)}
    />
  );
}

/** What to save. The router's own way to write the same thing stays. */
function changesOf(fields: Field[], before: Values, after: Values) {
  const changes: Record<string, Change> = {};
  for (const [name, values] of Object.entries(after)) {
    const list = fields.some((f) => f.name === name && f.kind === "list");
    const clean = values.map((v) => v.trim()).filter((v) => v);
    const old = list ? words(before[name]) : before[name];
    if (!same(old, clean)) changes[name] = { values: clean, list };
  }
  return changes;
}

/** A part of a form with a heading. */
export const FieldGroup = ({
  title,
  children,
}: {
  title: string;
  children: ReactNode;
}) => (
  <Fieldset variant="unstyled" legend={title} className="field-group">
    <Stack gap="md">{children}</Stack>
  </Fieldset>
);

/** What few people need. Stays in the form, so that opening it is no change. */
export function Rare({ children }: { children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const fields = useRef<HTMLDivElement>(null);
  // The button goes away.
  useEffect(() => {
    if (open)
      fields.current
        ?.querySelector<HTMLElement>("input, select, textarea")
        ?.focus();
  }, [open]);
  return (
    <>
      {!open && (
        <Button
          variant="subtle"
          size="compact-sm"
          px={0}
          style={{ alignSelf: "flex-start" }}
          rightSection={<IconChevronDown size={16} />}
          onClick={() => setOpen(true)}
        >
          Show more options
        </Button>
      )}
      <div ref={fields} hidden={!open}>
        <Stack gap="md">{children}</Stack>
      </div>
    </>
  );
}

type Kind = {
  /** Package and type in UCI. */
  of: [string, string];
  /** In the middle of a sentence, for example "port forward". */
  noun: string;
  fields: Field[] | ((entry: Entry) => Field[]);
  label: (entry: Entry) => string;
};

export function EntryForm({
  device,
  act,
  kind: { noun, fields: all, label },
  entry,
  naming,
  about,
  fixed,
  onClose,
}: Pick<TabProps, "device" | "act"> & {
  kind: Kind;
  entry: Entry;
  /** New sections need a name in UCI. */
  naming?: boolean;
  about?: ReactNode;
  /** Cannot be removed. */
  fixed?: boolean;
  onClose: () => void;
}) {
  const [name, setName] = useState(entry.name);
  const [edited, setEdited] = useState<Values>({});
  const isNew = entry.key === "new";
  const values = { ...entry.values, ...edited };
  const fields = typeof all === "function" ? all(entry) : all;
  const isSet = (f: Field) => (entry.values[f.name]?.length ?? 0) > 0;
  const possible = fields.filter((f) => !f.when || f.when(values) || isSet(f));
  const common = possible.filter((f) => !f.rare);
  const rare = possible.filter((f) => f.rare);
  const unset = rare.filter((f) => !isSet(f));
  const groups = [...new Set(common.map((f) => f.group))];
  const input = (field: Field) => (
    <Input
      key={field.name}
      field={field}
      values={values}
      hidden={entry.hidden.includes(field.name)}
      set={(change) => setEdited({ ...edited, ...change })}
    />
  );
  const others = entry.hidden.filter((h) => !fields.some((f) => f.name === h));
  const current = { ...entry, name, values };
  return (
    <FormDialog
      title={isNew ? `Add ${noun}` : label(entry)}
      act={act}
      action={() => {
        // New sections start with values nobody typed.
        const before = isNew ? {} : entry.values;
        const after = isNew ? values : edited;
        const changes = changesOf(fields, before, after);
        return save(device.id, (settings) =>
          change(settings, { ...entry, name }, changes, label(current)),
        );
      }}
      onClose={onClose}
      onSaved={onClose}
      remove={
        isNew || fixed
          ? undefined
          : {
              action: () =>
                save(device.id, (s) => remove(s, entry, label(entry))),
            }
      }
    >
      {about}
      {naming && isNew && (
        <TextInput
          label="Name"
          description="Up to 11 small letters, digits and _"
          required
          pattern="[a-z0-9_]{1,11}"
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
      )}
      {groups.map((group) => {
        const inputs = common.filter((f) => f.group === group).map(input);
        return group ? (
          <FieldGroup key={group} title={group}>
            {inputs}
          </FieldGroup>
        ) : (
          <Fragment key="">{inputs}</Fragment>
        );
      })}
      {rare.length > 0 && (
        <FieldGroup title="Advanced">
          {rare.filter(isSet).map(input)}
          {unset.length > 0 && <Rare>{unset.map(input)}</Rare>}
        </FieldGroup>
      )}
      {others.length > 0 && (
        <Text size="sm" c="dimmed">
          The router also has {others.join(", ")}, which can only be changed on
          the router itself. They stay as they are.
        </Text>
      )}
    </FormDialog>
  );
}

const STATES = {
  new: ["orange", "To be added"],
  changed: ["orange", "To be changed"],
  removed: ["red", "To be removed"],
  lost: ["red", "Gone from the router"],
} as const;

/** What is waiting to be applied, and what the site decides. */
export const EntryBadge = ({
  entry,
  device,
}: {
  entry: Entry;
  device: Device;
}) => {
  if (entry.fromSite)
    return (
      <Badge
        component="a"
        href={`#sites/${device.siteId}`}
        title={`Edit it in ${device.site}`}
        color="brand"
        variant="transparent"
        px={0}
        style={{
          color: "var(--mantine-color-brand-light-color)",
          cursor: "pointer",
        }}
        leftSection={<IconMapPin size={14} />}
      >
        From the site
      </Badge>
    );
  if (!entry.state) return null;
  const [color, text] = STATES[entry.state];
  return <Badge color={color}>{text}</Badge>;
};

/** A title that says how much below it the router does not have yet. */
const PendingTitle = ({ title, count }: { title: string; count: number }) =>
  count === 0 ? (
    title
  ) : (
    <Group gap="xs">
      {title}
      <Status color="orange">
        {count === 1 ? "1 change" : `${count} changes`} not applied
      </Status>
    </Group>
  );

/** Sections of one type, with everything needed to change them. */
export function EntryList({
  device,
  detail,
  act,
  kind,
  title,
  about,
  empty,
  start,
  naming,
  toggle,
  icon,
  only = () => true,
  fixed,
  warning,
  columns,
}: TabProps & {
  kind: Kind;
  title: string;
  about?: string;
  empty: string;
  /** Values of a new one. Without it, there is no button to add one. */
  start?: Values;
  naming?: boolean;
  /** The option that turns one on or off, and whether it says the opposite. */
  toggle?: { name: string; not: boolean };
  icon?: (entry: Entry) => ReactNode;
  only?: (entry: Entry) => boolean;
  /** Which ones cannot be removed. */
  fixed?: (entry: Entry) => boolean;
  /** Shown while editing one. */
  warning?: (entry: Entry) => ReactNode;
  columns: Column<Entry>[];
}) {
  const [editing, setEditing] = useState<Entry>();
  const { busy, error, run } = useAction();
  const [name, type] = kind.of;
  const list = entries(detail, name, type).filter(only);
  const canEdit = detail.fullControl;
  const mayEdit = useContext(CanEdit);
  const isGone = (e: Entry) => e.state === "removed" || e.state === "lost";
  const store = (change: (settings: DeviceSettings) => DeviceSettings) =>
    run(() => act(() => save(device.id, change)));

  return (
    <Section
      title={
        <PendingTitle
          title={title}
          count={list.filter((e) => e.state && !e.fromSite).length}
        />
      }
      about={list.length === 0 ? empty : about}
      action={
        start &&
        canEdit && (
          <Button
            className="edits"
            variant="light"
            style={{ flexShrink: 0 }}
            // There are several on a page.
            aria-label={`Add to ${title}`}
            leftSection={<IconPlus size={18} />}
            onClick={() => setEditing(newEntry(name, type, start))}
          >
            Add
          </Button>
        )
      }
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      <List
        items={list}
        id={(e) => e.key}
        title="Name"
        name={kind.label}
        icon={icon}
        badge={(e) => <EntryBadge entry={e} device={device} />}
        columns={columns}
        removed={isGone}
        onOpen={(e) =>
          canEdit && !isGone(e) && !e.fromSite && kind.fields.length > 0
            ? () => setEditing(e)
            : undefined
        }
        actions={(entry) => {
          const label = kind.label(entry);
          return (
            <>
              {canEdit && entry.state && !entry.fromSite && (
                <IconButton
                  label={`Undo the change to ${label}`}
                  disabled={busy}
                  onClick={() => store((s) => undo(s, entry))}
                >
                  <IconArrowBackUp size={18} />
                </IconButton>
              )}
              {toggle && !isGone(entry) && (
                <Switch
                  aria-label={`${label} is on`}
                  checked={
                    isOn(one(entry, toggle.name), !toggle.not) !== toggle.not
                  }
                  disabled={busy || !mayEdit || !canEdit || entry.fromSite}
                  onChange={(e) => {
                    const on = e.target.checked !== toggle.not;
                    const values = [on ? "1" : "0"];
                    const changes = { [toggle.name]: { values, list: false } };
                    store((s) => change(s, entry, changes, label));
                  }}
                />
              )}
            </>
          );
        }}
      />
      {editing && (
        <EntryForm
          device={device}
          act={act}
          kind={kind}
          entry={editing}
          naming={naming}
          about={warning?.(editing)}
          fixed={fixed?.(editing)}
          onClose={() => setEditing(undefined)}
        />
      )}
    </Section>
  );
}

/** The one section of its type, with its main values and a way to edit it. */
export function EntryCard({
  device,
  detail,
  act,
  kind,
  title,
  about,
  only = () => true,
  children,
}: TabProps & {
  kind: Kind;
  title: string;
  about?: string;
  /** Tells it from others, if there can be some. */
  only?: (entry: Entry) => boolean;
  children: (entry: Entry) => ReactNode;
}) {
  const [editing, setEditing] = useState(false);
  const { busy, error, run } = useAction();
  const entry = entries(detail, ...kind.of).find(only);
  if (!entry) return null;
  return (
    <Section
      title={<PendingTitle title={title} count={entry.state ? 1 : 0} />}
      about={about}
      action={
        detail.fullControl && (
          <Button.Group className="edits" style={{ flexShrink: 0 }}>
            {entry.state && (
              <Button
                variant="default"
                loading={busy}
                onClick={() =>
                  run(() => act(() => save(device.id, (s) => undo(s, entry))))
                }
              >
                Undo
              </Button>
            )}
            <Button
              variant="light"
              leftSection={<IconPencil size={18} />}
              onClick={() => setEditing(true)}
            >
              Edit
            </Button>
          </Button.Group>
        )
      }
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {children(entry)}
      {editing && (
        <EntryForm
          device={device}
          act={act}
          kind={kind}
          entry={entry}
          fixed
          onClose={() => setEditing(false)}
        />
      )}
    </Section>
  );
}
