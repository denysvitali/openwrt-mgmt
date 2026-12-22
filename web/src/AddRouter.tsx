import { type SubmitEvent, useEffect, useId, useState } from "react";
import type {
  Device,
  EnrollmentToken,
  Site,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import "./AddRouter.css";
import { installCommand } from "./Agent";
import type { Act } from "./App";
import * as api from "./api";
import { Code, Dialog, ErrorNotice, Icon, Key, nameOf, useAction } from "./ui";

const TOKEN_MS = 60 * 60 * 1000;

const focus = (element: HTMLElement | null) =>
  element?.focus({ preventScroll: true });

/** An open dialog. The device list is polled, `known` tells what is new. */
export type Adding = {
  /** Chosen already, if it was opened from a site. */
  site?: Site;
  created?: {
    site: Site;
    token: EnrollmentToken;
    expires: number;
    known: Set<bigint>;
  };
};

export function AddRouter({
  adding: { site, created },
  setAdding,
  sites,
  devices,
  latest,
  act,
}: {
  adding: Adding;
  setAdding: (adding?: Adding) => void;
  sites: Site[];
  devices: Device[];
  /** Agent version to install. */
  latest: string;
  act: Act;
}) {
  const only = sites.length === 1 ? sites[0] : undefined;
  const [siteId, setSiteId] = useState(String((site ?? only)?.id ?? ""));
  const [confirming, setConfirming] = useState(false);
  const { busy, error, run } = useAction();

  const found = devices.filter(
    (d) => d.site === created?.site.name && !created.known.has(d.id),
  );
  // Checked again on every poll.
  const expired = created !== undefined && Date.now() > created.expires;
  const waiting = created !== undefined && !expired && found.length === 0;

  useEffect(() => {
    if (!waiting) return;
    const onLeave = (event: Event) => event.preventDefault();
    addEventListener("beforeunload", onLeave);
    return () => {
      removeEventListener("beforeunload", onLeave);
      setConfirming(false);
    };
  }, [waiting]);

  function close() {
    if (waiting) setConfirming(true);
    else if (!busy) setAdding(undefined);
  }

  function createToken(event: SubmitEvent) {
    event.preventDefault();
    const chosen = sites.find((s) => String(s.id) === siteId);
    if (!chosen) return;
    run(() =>
      act(async () => {
        // The polled list may miss a router that was added just now.
        const before = await api.overview();
        const token = await api.addToken(chosen.id);
        setAdding({
          site: chosen,
          created: {
            site: chosen,
            token,
            expires: Date.now() + TOKEN_MS,
            known: new Set(before.devices.map((d) => d.id)),
          },
        });
      }),
    );
  }

  if (!created)
    return (
      <Dialog title="Add router" wide onClose={close}>
        <form className="add-router-form" onSubmit={createToken}>
          <label className="field">
            Site
            <select
              className="input"
              required
              value={siteId}
              onChange={(e) => setSiteId(e.target.value)}
            >
              <option value="" disabled>
                Choose a site
              </option>
              {sites.map((s) => (
                <option key={s.id} value={String(s.id)}>
                  {s.name}
                </option>
              ))}
            </select>
          </label>
          <p className="muted">
            The router needs a token to join this site. Anyone who has the token
            can ask to join for one hour, so create it when you are ready to set
            up the router.
          </p>
          {error && <ErrorNotice>{error}</ErrorNotice>}
          <div className="dialog-actions">
            <button
              type="button"
              className="button"
              aria-disabled={busy}
              onClick={close}
            >
              Cancel
            </button>
            <button
              type="submit"
              className="button primary"
              aria-disabled={busy}
            >
              {busy ? "Creating…" : "Create token"}
            </button>
          </div>
        </form>
      </Dialog>
    );

  const until = new Date(created.expires).toLocaleTimeString([], {
    hour: "2-digit",
    minute: "2-digit",
  });
  const approved = found.length > 0 && found.every((d) => d.approved);

  return (
    <Dialog title="Add router" wide onClose={close}>
      <p className="add-router-lead muted">
        For the site <strong>{created.site.name}</strong>
      </p>
      <ol className="add-router-steps">
        <li>
          <h3>Install the agent</h3>
          <p>
            The router needs OpenWrt 25.12 and an internet connection. Run this
            in a shell on it:
          </p>
          <Code label="Install command" text={installCommand(latest)} />
        </li>
        <li>
          <h3>Connect it</h3>
          <p>
            Run this on the router too. The token in it is shown only once and
            works until {until}.
          </p>
          <Code label="Connect commands" text={commands(created.token)} />
        </li>
        <li>
          <h3>Approve it</h3>
          <div role="status">
            {waiting && (
              <p className="add-router-status">
                <span className="add-router-pulse" />
                Waiting for the router…
              </p>
            )}
            {found.length > 0 && !approved && (
              <p>A new router asks to join. Approve it if it is yours.</p>
            )}
            {approved && (
              <p className="add-router-status good">
                <Icon name="check" />
                Approved. You are all set.
              </p>
            )}
            {expired && found.length === 0 && (
              <p>The token has expired and no router has joined.</p>
            )}
          </div>
          {waiting && (
            <p className="muted">
              It shows up here a few seconds after the commands ran. If it does
              not, run <code>logread -e openwrt-mgmt</code> on the router to see
              why.
            </p>
          )}
          {found.map((device) => (
            <Found key={device.id} device={device} act={act} />
          ))}
        </li>
      </ol>
      {confirming ? (
        <div className="add-router-confirm">
          <p id="add-router-confirm">
            <strong>Close before the router has joined?</strong> You cannot see
            these commands again. If you already ran them, the router still
            shows up under Routers.
          </p>
          <div className="dialog-actions">
            <button
              type="button"
              className="button"
              onClick={() => setAdding(undefined)}
            >
              Close anyway
            </button>
            <button
              type="button"
              className="button primary"
              aria-describedby="add-router-confirm"
              ref={focus}
              onClick={() => setConfirming(false)}
            >
              Keep open
            </button>
          </div>
        </div>
      ) : (
        <div className="dialog-actions">
          {expired && found.length === 0 && (
            <button
              type="button"
              className="button primary"
              onClick={() => setAdding({ site })}
            >
              Start again
            </button>
          )}
          <button
            type="button"
            className={approved ? "button primary" : "button"}
            onClick={close}
          >
            {approved ? "Done" : "Close"}
          </button>
        </div>
      )}
    </Dialog>
  );
}

function Found({ device, act }: { device: Device; act: Act }) {
  const { busy, error, run } = useAction();
  const keyId = useId();
  return (
    <div className="add-router-found">
      <div>
        <strong>{nameOf(device)}</strong>
        {device.model && <p>{device.model}</p>}
        <p>
          Key <Key id={keyId} value={device.fingerprint} />
        </p>
      </div>
      {device.approved ? (
        <span className="badge good">Approved</span>
      ) : (
        <button
          type="button"
          className="button primary"
          aria-disabled={busy}
          aria-label={`Approve ${nameOf(device)}`}
          aria-describedby={keyId}
          onClick={() => run(() => act(() => api.approve(device.id)))}
        >
          {busy ? "Approving…" : "Approve"}
        </button>
      )}
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </div>
  );
}

function commands({ url, token }: EnrollmentToken) {
  return `uci set openwrt-mgmt.agent.url='${url}'
uci set openwrt-mgmt.agent.token='${token}'
uci set openwrt-mgmt.agent.enabled='1'
uci commit openwrt-mgmt
/etc/init.d/openwrt-mgmt restart`;
}
