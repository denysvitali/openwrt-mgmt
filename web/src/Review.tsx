import { useState } from "react";
import {
  ConfigState,
  type Device,
  type DiffLine,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import "./Review.css";
import { Dialog, ErrorNotice, Icon, Key, useAction, useLoad } from "./ui";

const BADGES = {
  [ConfigState.UNSPECIFIED]: undefined,
  [ConfigState.CHANGED]: ["warn", "Changes to apply"],
  [ConfigState.QUEUED]: ["", "Waiting to apply"],
  [ConfigState.SENT]: ["", "Applying…"],
  [ConfigState.FAILED]: ["bad", "Apply failed"],
  [ConfigState.BLOCKED]: ["bad", "Cannot configure"],
};

export function ConfigBadge({ device }: { device: Device }) {
  const badge = BADGES[device.config];
  return badge && <span className={`badge ${badge[0]}`}>{badge[1]}</span>;
}

/** Whether there is something for an admin to review. */
export const needsReview = ({ config, localChanges }: Device) =>
  localChanges > 0 ||
  [ConfigState.CHANGED, ConfigState.FAILED, ConfigState.BLOCKED].includes(
    config,
  );

export function Diff({ lines }: { lines: DiffLine[] }) {
  if (lines.length === 0) return <p className="muted">No differences.</p>;
  return (
    <pre className="diff">
      {lines.map(({ added, text }) => (
        <span key={`${added}${text}`} className={added ? "added" : "removed"}>
          {added ? "+ " : "- "}
          {text}
        </span>
      ))}
    </pre>
  );
}

/** Shows what would change on the routers of a site, and applies it. */
export function Review({
  site,
  only,
  act,
  onClose,
}: {
  site: bigint;
  /** Just this router. */
  only?: bigint;
  act: Act;
  onClose: () => void;
}) {
  const { data, error } = useLoad(() => api.preview(site), []);
  const [skipped, setSkipped] = useState(new Set<bigint>());
  const [overwrite, setOverwrite] = useState(false);
  const { busy, error: failed, run } = useAction();

  const changes = data?.changes.filter((c) => !only || c.deviceId === only);
  const possible = changes?.filter((c) => !c.problem) ?? [];
  const chosen = possible.filter((c) => !skipped.has(c.deviceId));
  const edited = chosen.some((c) => c.localChanges.length > 0);
  const close = () => busy || onClose();

  async function apply() {
    const items = chosen.map(({ deviceId, digest }) => ({
      deviceId,
      digest,
      overwrite,
    }));
    if (await run(() => act(() => api.apply(items)))) onClose();
  }

  return (
    <Dialog title="Review changes" wide onClose={close}>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {!changes && !error && <p className="muted">Loading…</p>}
      {changes?.length === 0 && (
        <p>Every router has what the settings ask for.</p>
      )}
      {changes?.map((change) => (
        <section key={change.deviceId} className="review-router">
          <label className="check">
            <input
              type="checkbox"
              disabled={change.problem !== ""}
              checked={!change.problem && !skipped.has(change.deviceId)}
              onChange={(e) => {
                const next = new Set(skipped);
                if (e.target.checked) next.delete(change.deviceId);
                else next.add(change.deviceId);
                setSkipped(next);
              }}
            />
            <strong>{change.name || "Unnamed router"}</strong>
            <span className="muted">
              <Key value={change.fingerprint} />
            </span>
            {!change.online && (
              <span className="muted">offline, gets it once it is back</span>
            )}
          </label>
          {change.problem ? (
            <ErrorNotice>{change.problem}</ErrorNotice>
          ) : (
            <Diff lines={change.diff} />
          )}
          {change.localChanges.length > 0 && (
            <p className="review-edited">
              <Icon name="alert" />
              <span>
                Edited on the router: {change.localChanges.join(", ")}
              </span>
            </p>
          )}
        </section>
      ))}
      {edited && (
        <label className="check">
          <input
            type="checkbox"
            checked={overwrite}
            onChange={(e) => setOverwrite(e.target.checked)}
          />
          Overwrite what was edited on the routers
        </label>
      )}
      {possible.length > 0 && (
        <p className="muted">
          {chosen.length > 1 &&
            "One router goes first. The others follow once it works, and stay as they are if it does not. "}
          A router that loses contact goes back to its old config by itself.
          Wi-Fi and networks can be interrupted for a moment.
        </p>
      )}
      {failed && <ErrorNotice>{failed}</ErrorNotice>}
      <div className="dialog-actions">
        <button
          type="button"
          className="button"
          aria-disabled={busy}
          onClick={close}
        >
          {possible.length > 0 ? "Cancel" : "Close"}
        </button>
        {possible.length > 0 && (
          <button
            type="button"
            className="button primary"
            aria-disabled={busy || chosen.length === 0}
            onClick={() => chosen.length > 0 && apply()}
          >
            {busy
              ? "Applying…"
              : `Apply to ${chosen.length} ${chosen.length === 1 ? "router" : "routers"}`}
          </button>
        )}
      </div>
    </Dialog>
  );
}
