import {
  ActionIcon,
  Alert,
  Button,
  Card,
  CopyButton,
  Group,
  Code as Inline,
  Modal,
  Stack,
  Text,
  Title,
} from "@mantine/core";
import { useMediaQuery } from "@mantine/hooks";
import {
  IconAlertTriangle,
  IconCheck,
  IconCopy,
  IconTrash,
} from "@tabler/icons-react";
import {
  type ReactNode,
  type SubmitEvent,
  useEffect,
  useRef,
  useState,
} from "react";
import type { Device } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";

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

/** A modal that is open while it is rendered. */
export function Dialog({
  title,
  wide,
  onClose,
  children,
}: {
  title: string;
  wide?: boolean;
  onClose: () => void;
  children: ReactNode;
}) {
  const mobile = useIsMobile();
  // Mantine only gives the focus back if a modal closes before it goes away.
  const [opener] = useState(() => document.activeElement);
  useEffect(
    () => () => {
      if (opener instanceof HTMLElement && opener.isConnected)
        opener.focus({ preventScroll: true });
    },
    [opener],
  );
  return (
    <Modal
      opened
      centered
      onClose={onClose}
      size={wide ? "xl" : "md"}
      fullScreen={mobile}
      radius={mobile ? 0 : undefined}
      returnFocus={false}
      closeButtonProps={{ "aria-label": "Close" }}
      title={
        <Text span fw={650} size="lg">
          {title}
        </Text>
      }
    >
      <Stack gap="md">{children}</Stack>
    </Modal>
  );
}

/** The buttons at the end of a dialog. */
export const Actions = ({ children }: { children: ReactNode }) => (
  <Group className="form-actions" justify="flex-end" gap="sm">
    {children}
  </Group>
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
  const { busy, error, run } = useAction();
  const close = () => busy || onClose();
  const perform = async (what: () => Promise<unknown>) => {
    if (await run(() => act(what))) onSaved();
  };
  return (
    <Dialog title={title} onClose={close}>
      <form
        onSubmit={(event: SubmitEvent) => {
          event.preventDefault();
          perform(action);
        }}
      >
        <Stack gap="md">
          {children}
          {error && <ErrorNotice>{error}</ErrorNotice>}
          <Actions>
            {remove && (
              <Button
                variant="subtle"
                color="red"
                mr="auto"
                px="xs"
                leftSection={<IconTrash size={18} />}
                disabled={busy}
                onClick={() => perform(remove.action)}
              >
                {remove.label ?? "Remove"}
              </Button>
            )}
            <Button variant="default" disabled={busy} onClick={close}>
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
              onClick={copy}
            >
              {copied ? "Copied" : "Copy"}
            </Button>
          )}
        </CopyButton>
      </Group>
      <pre className="code">{text}</pre>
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
    <Group justify="space-between" align="flex-start" gap="sm" wrap="nowrap">
      <div style={{ minWidth: 0 }}>
        {back && (
          <Text
            component="a"
            href={back.href}
            size="sm"
            c="dimmed"
            style={{ textDecoration: "none" }}
          >
            ‹ {back.label}
          </Text>
        )}
        <Title order={1} size="h2">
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
    <Card component="section">
      <Stack gap="md">
        <Group justify="space-between" align="flex-start" gap="sm">
          <div style={{ flex: "1 1 170px" }}>
            <Title order={2} size="h4">
              {title}
            </Title>
            {about && (
              <Text c="dimmed" size="sm">
                {about}
              </Text>
            )}
          </div>
          {action}
        </Group>
        {children}
      </Stack>
    </Card>
  );
}

/** Something in the list of a section. */
export function Row({
  icon,
  title,
  facts,
  removed,
  children,
}: {
  icon?: ReactNode;
  title: ReactNode;
  facts?: ReactNode;
  removed?: boolean;
  /** Buttons. */
  children?: ReactNode;
}) {
  return (
    <li className={removed ? "row-removed" : undefined}>
      {icon}
      <div className="row-main">
        <Text component="div" fw={550}>
          {title}
        </Text>
        {facts && <div className="row-facts">{facts}</div>}
      </div>
      {children}
    </li>
  );
}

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
