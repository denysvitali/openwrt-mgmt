import {
  Badge,
  Button,
  NativeSelect,
  PasswordInput,
  Switch,
  TagsInput,
  Text,
  TextInput,
  ThemeIcon,
} from "@mantine/core";
import { IconArrowBackUp, IconPencil, IconPlus } from "@tabler/icons-react";
import { type ReactNode, useState } from "react";
import type {
  Device,
  DeviceDetail,
} from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { DeviceSettings } from "../../gen/openwrt_mgmt/settings/v1/settings_pb";
import type { Act } from "../App";
import * as api from "../api";
import {
  ErrorNotice,
  FormDialog,
  IconButton,
  Row,
  Section,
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
  const shown = fields.filter(
    (f) => !f.when || f.when(values) || entry.values[f.name]?.length,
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
      {shown.map((field) => (
        <Input
          key={field.name}
          field={field}
          values={values}
          hidden={entry.hidden.includes(field.name)}
          set={(change) => setEdited({ ...edited, ...change })}
        />
      ))}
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
  new: ["blue", "New"],
  changed: ["orange", "Changed"],
  removed: ["red", "To be removed"],
  lost: ["red", "Gone from the router"],
} as const;

/** What is waiting to be applied, and what the site decides. */
export const EntryBadge = ({ entry }: { entry: Entry }) => {
  if (entry.fromSite) return <Badge color="gray">From the site</Badge>;
  if (!entry.state) return null;
  const [color, text] = STATES[entry.state];
  return <Badge color={color}>{text}</Badge>;
};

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
  facts,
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
  facts: (entry: Entry) => ReactNode;
}) {
  const [editing, setEditing] = useState<Entry>();
  const { busy, error, run } = useAction();
  const [name, type] = kind.of;
  const list = entries(detail, name, type).filter(only);
  const canEdit = detail.fullControl;
  const store = (change: (settings: DeviceSettings) => DeviceSettings) =>
    run(() => act(() => save(device.id, change)));

  return (
    <Section
      title={title}
      about={list.length === 0 ? empty : about}
      action={
        start &&
        canEdit && (
          <Button
            className="edits"
            variant="light"
            style={{ flexShrink: 0 }}
            leftSection={<IconPlus size={18} />}
            onClick={() => setEditing(newEntry(name, type, start))}
          >
            Add
          </Button>
        )
      }
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {list.length > 0 && (
        <ul className="rows">
          {list.map((entry) => {
            const label = kind.label(entry);
            const isGone = entry.state === "removed" || entry.state === "lost";
            const isSettled = !entry.state || entry.fromSite;
            return (
              <Row
                key={entry.key}
                removed={isGone}
                icon={
                  icon && (
                    <ThemeIcon variant="light" size="lg" visibleFrom="xs">
                      {icon(entry)}
                    </ThemeIcon>
                  )
                }
                title={label}
                facts={
                  <>
                    <EntryBadge entry={entry} />
                    {facts(entry)}
                  </>
                }
              >
                {canEdit && !isSettled && (
                  <IconButton
                    label={`Undo the change to ${label}`}
                    disabled={busy}
                    onClick={() => store((s) => undo(s, entry))}
                  >
                    <IconArrowBackUp size={18} />
                  </IconButton>
                )}
                {toggle && !isGone && (
                  <Switch
                    aria-label={`${label} is on`}
                    checked={
                      isOn(one(entry, toggle.name), !toggle.not) !== toggle.not
                    }
                    disabled={busy || !canEdit || entry.fromSite}
                    onChange={(e) => {
                      const on = e.target.checked !== toggle.not;
                      const values = [on ? "1" : "0"];
                      const changes = {
                        [toggle.name]: { values, list: false },
                      };
                      store((s) => change(s, entry, changes, label));
                    }}
                  />
                )}
                {canEdit &&
                  !isGone &&
                  !entry.fromSite &&
                  kind.fields.length > 0 && (
                    <IconButton
                      label={`Edit ${label}`}
                      onClick={() => setEditing(entry)}
                    >
                      <IconPencil size={18} />
                    </IconButton>
                  )}
              </Row>
            );
          })}
        </ul>
      )}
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
  children,
}: TabProps & {
  kind: Kind;
  title: string;
  about?: string;
  children: (entry: Entry) => ReactNode;
}) {
  const [editing, setEditing] = useState(false);
  const { busy, error, run } = useAction();
  const entry = entries(detail, ...kind.of)[0];
  if (!entry) return null;
  return (
    <Section
      title={title}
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
      {entry.state && (
        <div>
          <EntryBadge entry={entry} />
        </div>
      )}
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
