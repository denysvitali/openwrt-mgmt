import { type SubmitEvent, useId, useRef, useState } from "react";
import type { Device, Site } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import { needsReview } from "./Review";
import "./Sites.css";
import { Icon, useAction } from "./ui";

const focus = (element: HTMLElement | null) => element?.focus();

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
  const [startedEmpty] = useState(sites.length === 0);

  if (sites.length === 0)
    return (
      <div className="sites">
        <h1>Sites</h1>
        <div className="card empty">
          <Icon name="site" />
          <h2>Add your first site</h2>
          <p>
            A site is a place with routers, such as a home or an office. Once
            you have one, you can add routers to it.
          </p>
          <AddSite sites={sites} act={act} />
        </div>
      </div>
    );

  return (
    <div className="sites">
      <div className="sites-head">
        <div>
          <h1>Sites</h1>
          <p className="muted">Open a site to set up its Wi-Fi and networks.</p>
        </div>
        <AddSite sites={sites} act={act} />
      </div>
      <ul className="card sites-list">
        {sites.map((site) => (
          <Row
            key={site.id}
            site={site}
            devices={devices.filter((d) => d.site === site.name)}
            // The form that had the focus is gone, and this is the next step.
            focused={startedEmpty && sites.length === 1}
            onAddRouter={onAddRouter}
          />
        ))}
      </ul>
    </div>
  );
}

function Row({
  site,
  devices,
  focused,
  onAddRouter,
}: {
  site: Site;
  devices: Device[];
  focused: boolean;
  onAddRouter: (site: Site) => void;
}) {
  const approved = devices.filter((d) => d.approved);
  const total = approved.length;
  const online = approved.filter((d) => d.online).length;
  const pending = devices.length - total;
  const review = approved.filter(needsReview).length;
  return (
    <li>
      <div className="sites-name">
        <Icon name="site" />
        <div>
          <h2>
            <a href={`#sites/${site.id}`}>{site.name}</a>
          </h2>
          <p className="muted">
            {devices.length === 0
              ? "No routers yet"
              : `${total} ${total === 1 ? "router" : "routers"}`}
          </p>
        </div>
      </div>
      <div className="sites-counts">
        {review > 0 && <span className="badge warn">{review} to review</span>}
        {pending > 0 && (
          <span className="badge warn">{pending} to approve</span>
        )}
        {total > online && (
          <span className="badge bad dot">{total - online} offline</span>
        )}
        {online > 0 && <span className="badge good dot">{online} online</span>}
      </div>
      <button
        type="button"
        className="button edits"
        ref={focused ? focus : undefined}
        aria-label={`Add router to ${site.name}`}
        onClick={() => onAddRouter(site)}
      >
        <Icon name="plus" />
        <span>
          Add<span className="sites-wide"> router</span>
        </span>
      </button>
    </li>
  );
}

function AddSite({ sites, act }: { sites: Site[]; act: Act }) {
  const [name, setName] = useState("");
  const [invalid, setInvalid] = useState("");
  const [added, setAdded] = useState("");
  const { busy, error, run } = useAction();
  const input = useRef<HTMLInputElement>(null);
  const id = useId();
  const problem = invalid || error;

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (busy) return;
    const trimmed = name.trim();
    setAdded("");
    // The server ignores a name it already has, without an error.
    const wrong = !trimmed
      ? "Enter a name"
      : sites.some((s) => s.name === trimmed)
        ? "You already have a site with this name"
        : "";
    setInvalid(wrong);
    if (!wrong && (await run(() => act(() => api.addSite(trimmed))))) {
      // Keeps what was typed in the meantime.
      setName((now) => (now === name ? "" : now));
      setAdded(trimmed);
    }
    input.current?.focus();
  }

  return (
    <form className="sites-form edits" onSubmit={submit}>
      <label htmlFor={id}>New site</label>
      <div className="sites-input">
        <input
          id={id}
          ref={input}
          className="input"
          placeholder="Name, such as Office"
          maxLength={64}
          autoComplete="off"
          aria-invalid={problem !== ""}
          aria-describedby={`${id}-message`}
          value={name}
          onChange={(e) => {
            setName(e.target.value);
            setInvalid("");
          }}
        />
        <button type="submit" className="button primary" aria-disabled={busy}>
          Add site
        </button>
      </div>
      <div
        id={`${id}-message`}
        role="status"
        className={problem ? "sites-message bad" : "sites-message muted"}
      >
        {problem || (added && `Added ${added}`)}
      </div>
    </form>
  );
}
