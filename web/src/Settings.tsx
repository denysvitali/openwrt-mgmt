import { type ReactNode, type SubmitEvent, useState } from "react";
import {
  type ApiKey,
  type Invitation,
  LoginMethod,
  type Member,
  type Membership,
  Role,
  type Session,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";
import "./Settings.css";
import { Code, Dialog, ErrorNotice, Icon, useAction, useLoad } from "./ui";

const ROLES = [
  [Role.VIEWER, "Viewer", "Can look at everything"],
  [Role.EDITOR, "Editor", "Can also change sites and routers"],
  [Role.ADMIN, "Admin", "Can also decide who has access"],
] as const;
const roleName = (role: Role) => ROLES.find(([r]) => r === role)?.[1] ?? "";
const EXPIRY = [
  [90, "In 90 days"],
  [365, "In a year"],
  [0, "Never"],
] as const;

const day = (seconds: bigint) =>
  new Date(Number(seconds) * 1000).toLocaleDateString([], {
    dateStyle: "medium",
  });

type Editing =
  | { kind: "invite" }
  | { kind: "member"; member: Member }
  | { kind: "withdraw"; invitation: Invitation }
  | { kind: "key" }
  | { kind: "remove-key"; apiKey: ApiKey }
  | { kind: "org"; org?: Membership };

/** Who has access. For admins of the org, and of the server. */
export function Settings({
  session,
  org,
  act,
  onOrgsChanged,
}: {
  session: Session;
  org: Membership;
  act: Act;
  onOrgsChanged: () => void;
}) {
  const members = useLoad(api.members, []);
  const keys = useLoad(api.keys, []);
  const [editing, setEditing] = useState<Editing>();
  const close = () => setEditing(undefined);
  const saved = (reload: () => void) => () => {
    close();
    reload();
  };

  return (
    <div className="detail">
      <header className="detail-header">
        <h1>Settings</h1>
      </header>

      <section className="card detail-section">
        <header>
          <h2>People in {org.name}</h2>
          <button
            type="button"
            className="button"
            onClick={() => setEditing({ kind: "invite" })}
          >
            <Icon name="plus" />
            Allow someone
          </button>
        </header>
        <p className="muted">
          {session.method === LoginMethod.GOOGLE
            ? "They log in with the Google account of that address. Nobody gets an email, so tell them. Who is logged in already sees the invitation after logging in again."
            : "Everyone uses the one password now. This list counts once logging in with Google is set up on the server."}
        </p>
        {members.error && <ErrorNotice>{members.error}</ErrorNotice>}
        <ul>
          {members.data?.members.map((member) => (
            <li key={member.id}>
              <strong>{member.email || member.name}</strong>
              <div className="site-facts">
                <span>
                  {member.lastLogin === undefined
                    ? "Never logged in"
                    : `Last login ${day(member.lastLogin)}`}
                </span>
                <span className="badge">{roleName(member.role)}</span>
              </div>
              <button
                type="button"
                className="button"
                aria-label={`Edit ${member.email || member.name}`}
                onClick={() => setEditing({ kind: "member", member })}
              >
                Edit
              </button>
            </li>
          ))}
          {members.data?.invitations.map((invitation) => (
            <li key={`invited-${invitation.id}`}>
              <strong>{invitation.email}</strong>
              <div className="site-facts">
                <span>Has not joined yet</span>
                <span className="badge">{roleName(invitation.role)}</span>
              </div>
              <button
                type="button"
                className="button"
                aria-label={`Withdraw the invitation of ${invitation.email}`}
                onClick={() => setEditing({ kind: "withdraw", invitation })}
              >
                Withdraw
              </button>
            </li>
          ))}
        </ul>
      </section>

      <section className="card detail-section">
        <header>
          <h2>API keys</h2>
          <button
            type="button"
            className="button"
            onClick={() => setEditing({ kind: "key" })}
          >
            <Icon name="plus" />
            Add key
          </button>
        </header>
        <p className="muted">
          For scripts and other programs. A key works for {org.name} only, and
          cannot change who has access.
        </p>
        {keys.error && <ErrorNotice>{keys.error}</ErrorNotice>}
        <ul>
          {keys.data?.keys.map((key) => (
            <li key={key.id}>
              <strong>{key.name}</strong>
              <div className="site-facts">
                <span>By {key.createdBy}</span>
                <span>
                  {key.lastUsed === undefined
                    ? "Never used"
                    : `Last used ${day(key.lastUsed)}`}
                </span>
                {key.expiresAt !== undefined &&
                  (Number(key.expiresAt) * 1000 < Date.now() ? (
                    <span className="badge bad">Expired</span>
                  ) : (
                    <span>Expires {day(key.expiresAt)}</span>
                  ))}
                <span className="badge">{roleName(key.role)}</span>
              </div>
              <button
                type="button"
                className="button"
                aria-label={`Remove ${key.name}`}
                onClick={() => setEditing({ kind: "remove-key", apiKey: key })}
              >
                Remove
              </button>
            </li>
          ))}
        </ul>
      </section>

      {session.operator && (
        <section className="card detail-section">
          <header>
            <h2>Organizations</h2>
            <button
              type="button"
              className="button"
              onClick={() => setEditing({ kind: "org" })}
            >
              <Icon name="plus" />
              Add organization
            </button>
          </header>
          <p className="muted">
            Each has its own sites, routers, people and keys. Only admins of the
            server see this list.
          </p>
          <ul>
            {session.orgs.map((other) => (
              <li key={other.id}>
                <strong>{other.name}</strong>
                <button
                  type="button"
                  className="button"
                  aria-label={`Edit ${other.name}`}
                  onClick={() => setEditing({ kind: "org", org: other })}
                >
                  Edit
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}

      {editing?.kind === "invite" && (
        <MemberForm act={act} onClose={close} onSaved={saved(members.reload)} />
      )}
      {editing?.kind === "member" && (
        <MemberForm
          member={editing.member}
          act={act}
          onClose={close}
          onSaved={saved(members.reload)}
        />
      )}
      {editing?.kind === "withdraw" && (
        <Form
          title="Withdraw invitation?"
          save="Withdraw"
          danger
          act={act}
          action={() => api.removeInvitation(editing.invitation.id)}
          onClose={close}
          onSaved={saved(members.reload)}
        >
          <p>
            <strong>{editing.invitation.email}</strong> can no longer join{" "}
            {org.name}.
          </p>
        </Form>
      )}
      {editing?.kind === "key" && (
        <KeyForm act={act} onClose={saved(keys.reload)} />
      )}
      {editing?.kind === "remove-key" && (
        <Form
          title="Remove API key?"
          save="Remove key"
          danger
          act={act}
          action={() => api.removeKey(editing.apiKey.id)}
          onClose={close}
          onSaved={saved(keys.reload)}
        >
          <p>
            Programs that use <strong>{editing.apiKey.name}</strong> lose access
            at once.
          </p>
        </Form>
      )}
      {editing?.kind === "org" && (
        <OrgForm
          org={editing.org}
          act={act}
          onClose={close}
          onSaved={saved(onOrgsChanged)}
        />
      )}
    </div>
  );
}

function Form({
  title,
  save,
  danger,
  act,
  action,
  onClose,
  onSaved,
  remove,
  children,
}: {
  title: string;
  save: string;
  danger?: boolean;
  act: Act;
  action: () => Promise<unknown>;
  onClose: () => void;
  onSaved: () => void;
  remove?: () => Promise<unknown>;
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
        className="form"
        onSubmit={(event: SubmitEvent) => {
          event.preventDefault();
          perform(action);
        }}
      >
        {children}
        {error && <ErrorNotice>{error}</ErrorNotice>}
        <div className="dialog-actions">
          {remove && (
            <button
              type="button"
              className="button ghost form-remove"
              aria-disabled={busy}
              onClick={() => perform(remove)}
            >
              <Icon name="trash" />
              Remove
            </button>
          )}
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
            className={danger ? "button danger" : "button primary"}
            aria-disabled={busy}
          >
            {save}
          </button>
        </div>
      </form>
    </Dialog>
  );
}

function RoleField({
  role,
  roles,
  onChange,
}: {
  role: Role;
  roles: readonly (typeof ROLES)[number][];
  onChange: (role: Role) => void;
}) {
  return (
    <fieldset className="settings-roles">
      <legend>Role</legend>
      {roles.map(([value, name, explanation]) => (
        <label key={value}>
          <input
            type="radio"
            name="role"
            checked={role === value}
            onChange={() => onChange(value)}
          />
          <span>
            {name}
            <small>{explanation}</small>
          </span>
        </label>
      ))}
    </fieldset>
  );
}

function MemberForm({
  member,
  act,
  onClose,
  onSaved,
}: {
  member?: Member;
  act: Act;
  onClose: () => void;
  onSaved: () => void;
}) {
  const [email, setEmail] = useState(member?.email ?? "");
  const [role, setRole] = useState(member?.role ?? Role.EDITOR);
  return (
    <Form
      title={member ? member.email || member.name : "Allow someone"}
      save={member ? "Save" : "Allow"}
      act={act}
      action={() => api.saveMember(email, role)}
      onClose={onClose}
      onSaved={onSaved}
      remove={member && (() => api.removeMember(member.id))}
    >
      {!member && (
        <label className="field">
          Email address of the Google account
          <input
            className="input"
            type="email"
            required
            autoComplete="off"
            value={email}
            onChange={(e) => setEmail(e.target.value)}
          />
        </label>
      )}
      <RoleField role={role} roles={ROLES} onChange={setRole} />
      {member && (
        <p className="muted">
          If you remove them, API keys they created keep working. Remove those
          separately.
        </p>
      )}
    </Form>
  );
}

function KeyForm({ act, onClose }: { act: Act; onClose: () => void }) {
  const [name, setName] = useState("");
  const [role, setRole] = useState(Role.VIEWER);
  const [expires, setExpires] = useState<number>(365);
  const [key, setKey] = useState("");
  if (key)
    return (
      <Dialog title={`Key ${name}`} wide onClose={onClose}>
        <p>Copy the key now, it is shown only once.</p>
        <Code label="API key" text={key} />
        <p>To try it out:</p>
        <Code
          label="Example"
          text={`curl -H "Authorization: Bearer ${key}" -H "Accept: application/json" ${location.origin}/api/overview`}
        />
        <div className="dialog-actions">
          <button type="button" className="button primary" onClick={onClose}>
            Done
          </button>
        </div>
      </Dialog>
    );
  return (
    <Form
      title="Add API key"
      save="Create key"
      act={act}
      action={async () => {
        setKey((await api.addKey(name, role, expires)).key);
      }}
      onClose={onClose}
      onSaved={() => {}}
    >
      <label className="field">
        Name
        <input
          className="input"
          required
          maxLength={64}
          placeholder="Backup script"
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
      </label>
      <RoleField role={role} roles={ROLES.slice(0, 2)} onChange={setRole} />
      <label className="field">
        Expires
        <select
          className="input"
          value={expires}
          onChange={(e) => setExpires(Number(e.target.value))}
        >
          {EXPIRY.map(([days, label]) => (
            <option key={days} value={days}>
              {label}
            </option>
          ))}
        </select>
      </label>
    </Form>
  );
}

function OrgForm({
  org,
  act,
  onClose,
  onSaved,
}: {
  org?: Membership;
  act: Act;
  onClose: () => void;
  onSaved: () => void;
}) {
  const [name, setName] = useState(org?.name ?? "");
  return (
    <Form
      title={org ? org.name : "Add organization"}
      save={org ? "Save" : "Add"}
      act={act}
      action={() => (org ? api.renameOrg(org.id, name) : api.addOrg(name))}
      onClose={onClose}
      onSaved={onSaved}
      remove={org && (() => api.removeOrg(org.id))}
    >
      <label className="field">
        Name
        <input
          className="input"
          required
          maxLength={64}
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
      </label>
    </Form>
  );
}
