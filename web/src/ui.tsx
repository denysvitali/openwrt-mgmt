import {
  type ReactNode,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import type { Device } from "../gen/openwrt_mgmt/portal/v1/portal_pb";

// Drawn on a 24x24 grid with a 2 unit stroke.
const ICONS = {
  alert:
    "M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0Z",
  check: "m5 12.5 4.5 4.5L19 7.5",
  close: "M6 6l12 12M18 6 6 18",
  copy: "M9 9h11v11H9zM5 15H4V4h11v1",
  person: "M12 4a4 4 0 1 0 0 8 4 4 0 0 0 0-8ZM4 21a8 8 0 0 1 16 0",
  plus: "M12 5v14M5 12h14",
  router:
    "M3 14h18v6H3zM7 17h.01M11 17h.01M17 14v-4M13.8 7.5a4.5 4.5 0 0 1 6.4 0M11 4.7a8.5 8.5 0 0 1 12 0",
  search: "M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14ZM16 16l4.5 4.5",
  site: "M12 21s7-6.2 7-11.5a7 7 0 0 0-14 0C5 14.8 12 21 12 21ZM12 7.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 0 0 0-5Z",
  trash: "M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3",
};

/** Decorative: the text next to it, or the button's label, carries the meaning. */
export function Icon({ name }: { name: keyof typeof ICONS }) {
  return (
    <svg
      className="icon"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d={ICONS[name]} />
    </svg>
  );
}

export function ErrorNotice({ children }: { children: ReactNode }) {
  return (
    <div className="notice" role="alert">
      <Icon name="alert" />
      <span>{children}</span>
    </div>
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
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const close = useRef(onClose);
  close.current = onClose;
  // A layout effect closes it before it leaves the page. Only then does the
  // focus go back to what opened it.
  useLayoutEffect(() => {
    const element = dialog.current;
    element?.showModal();
    return () => element?.close();
  }, []);
  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key !== "Escape" || event.isComposing) return;
      event.preventDefault();
      close.current();
    }
    addEventListener("keydown", onKey);
    return () => removeEventListener("keydown", onKey);
  }, []);
  return (
    <dialog
      ref={dialog}
      className={wide ? "dialog wide" : "dialog"}
      aria-labelledby={titleId}
      tabIndex={-1}
      onCancel={(event) => {
        event.preventDefault();
        onClose();
      }}
      // Browsers let a page refuse only the first of two attempts to close it.
      onClose={({ currentTarget }) => {
        if (currentTarget.isConnected && !currentTarget.open)
          currentTarget.showModal();
      }}
    >
      <header>
        <h2 id={titleId}>{title}</h2>
        <button
          type="button"
          className="button ghost square"
          aria-label="Close"
          onClick={onClose}
        >
          <Icon name="close" />
        </button>
      </header>
      <div className="dialog-body">{children}</div>
    </dialog>
  );
}

/**
 * Tracks one action at a time, so its error shows up next to its button.
 * Mark the button with `aria-disabled`: `disabled` would drop the focus.
 */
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
    <code className="key" id={id}>
      {value.match(/.{1,4}/g)?.map((group, i) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: groups can repeat
        <span key={i}>{group}</span>
      ))}
    </code>
  );
}

/** Keeps the place of keyboard users when the element they were on goes away. */
export function useFocusRescue() {
  useEffect(() => {
    let last: Node | undefined;
    const onFocus = (event: FocusEvent) => {
      last = event.target as Node;
    };
    const observer = new MutationObserver(() => {
      if (!last || last.isConnected) return;
      if (document.activeElement !== document.body) return;
      last = undefined;
      const target =
        document.querySelector<HTMLElement>("dialog[open]") ??
        document.querySelector<HTMLElement>("main");
      target?.focus({ preventScroll: true });
    });
    addEventListener("focusin", onFocus);
    observer.observe(document.body, { childList: true, subtree: true });
    return () => {
      removeEventListener("focusin", onFocus);
      observer.disconnect();
    };
  }, []);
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
  const pre = useRef<HTMLPreElement>(null);
  const [result, setResult] = useState<"copied" | "selected">();

  useEffect(() => {
    if (result !== "copied") return;
    const timer = setTimeout(() => setResult(undefined), 2500);
    return () => clearTimeout(timer);
  }, [result]);

  async function copy() {
    try {
      // Missing if the portal is opened over plain HTTP.
      await navigator.clipboard.writeText(text);
      setResult("copied");
    } catch {
      if (pre.current) getSelection()?.selectAllChildren(pre.current);
      setResult("selected");
    }
  }

  return (
    <div className="code-block">
      <div>
        <span className="muted" role="status">
          {result === "selected"
            ? "Cannot copy. The text is selected, copy it yourself."
            : label}
          {result === "copied" && (
            <span className="visually-hidden"> copied</span>
          )}
        </span>
        <button
          type="button"
          className="button ghost"
          aria-label={`Copy ${label}`}
          onClick={copy}
        >
          <Icon name={result === "copied" ? "check" : "copy"} />
          {result === "copied" ? "Copied" : "Copy"}
        </button>
      </div>
      <pre ref={pre}>{text}</pre>
    </div>
  );
}
