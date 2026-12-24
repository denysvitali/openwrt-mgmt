import {
  Button,
  Checkbox,
  NativeSelect,
  Radio,
  Stack,
  Text,
  TextInput,
} from "@mantine/core";
import { IconPlus, IconTrash } from "@tabler/icons-react";
import { useState } from "react";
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
import { day } from "./format";
import { Notifications } from "./Notifications";
import {
  Actions,
  Code,
  Dialog,
  ErrorNotice,
  FormDialog,
  Header,
  IconButton,
  List,
  Section,
  Status,
  useLoad,
} from "./ui";

const ROLES = [
  [Role.VIEWER, "Viewer", "Can look at everything"],
  [Role.EDITOR, "Editor", "Can also change sites and routers"],
  [Role.ADMIN, "Admin", "Can also decide who has access"],
] as const;
const EXPIRY = [
  { value: "90", label: "In 90 days" },
  { value: "365", label: "In a year" },
  { value: "0", label: "Never" },
];

const roleName = (role: Role) => ROLES.find(([r]) => r === role)?.[1];

type Editing =
  | { kind: "invite" }
  | { kind: "member"; member: Member }
  | { kind: "withdraw"; invitation: Invitation }
  | { kind: "key" }
  | { kind: "remove-key"; apiKey: ApiKey }
  | { kind: "org"; org?: Membership };

/** Who has access, and where notifications go. For admins of the org, and of the server. */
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
  const add = (label: string, what: Editing) => (
    <Button
      variant="light"
      style={{ flexShrink: 0 }}
      leftSection={<IconPlus size={18} />}
      onClick={() => setEditing(what)}
    >
      {label}
    </Button>
  );
  const people = [
    ...(members.data?.members ?? []).map((member) => ({
      id: member.id,
      invited: false,
      name: member.email || member.name,
      role: member.role,
      seen: member.lastLogin === undefined ? "Never" : day(member.lastLogin),
      edit: { kind: "member", member } as Editing,
    })),
    ...(members.data?.invitations ?? []).map((invitation) => ({
      id: invitation.id,
      invited: true,
      name: invitation.email,
      role: invitation.role,
      seen: <Status color="gray">Has not joined yet</Status>,
      edit: { kind: "withdraw", invitation } as Editing,
    })),
  ];

  return (
    <>
      <Header
        title="Settings"
        about={`Access to ${org.name}, and its notifications`}
      />

      <Section
        title="People"
        about={
          session.method === LoginMethod.PASSWORD
            ? "Everyone uses the one password now. This list counts once logging in with Google or another provider is set up on the server."
            : `They log in with the ${session.provider} account of that address. Nobody gets an email, so tell them. Who is logged in already sees the invitation after logging in again.`
        }
        action={add("Allow someone", { kind: "invite" })}
      >
        {members.error && <ErrorNotice>{members.error}</ErrorNotice>}
        <List
          items={people}
          id={(p) => `${p.invited}${p.id}`}
          title="Person"
          name={(p) => p.name}
          columns={[
            { title: "Role", plain: true, cell: (p) => roleName(p.role) },
            { title: "Last login", cell: (p) => p.seen },
          ]}
          onOpen={(p) => () => setEditing(p.edit)}
        />
      </Section>

      <Section
        title="API keys"
        about={`For scripts and other programs. A key works for ${org.name} only, and cannot change who has access.`}
        action={add("Add key", { kind: "key" })}
      >
        {keys.error && <ErrorNotice>{keys.error}</ErrorNotice>}
        <List
          items={keys.data?.keys ?? []}
          id={(k) => k.id}
          title="Name"
          name={(k) => k.name}
          columns={[
            { title: "Role", plain: true, cell: (k) => roleName(k.role) },
            { title: "Created by", cell: (k) => k.createdBy },
            {
              title: "Last used",
              cell: (k) =>
                k.lastUsed === undefined ? "Never" : day(k.lastUsed),
            },
            {
              title: "Expires",
              cell: (k) =>
                k.expiresAt === undefined ? (
                  "Never"
                ) : Number(k.expiresAt) * 1000 < Date.now() ? (
                  <Status color="red">Expired</Status>
                ) : (
                  day(k.expiresAt)
                ),
            },
          ]}
          actions={(k) => (
            <IconButton
              label={`Remove ${k.name}`}
              onClick={() => setEditing({ kind: "remove-key", apiKey: k })}
            >
              <IconTrash size={18} />
            </IconButton>
          )}
        />
      </Section>

      <Notifications act={act} />

      {session.operator && (
        <Section
          title="Organizations"
          about="Each has its own sites, routers, people and keys. Only admins of the server see this list."
          action={add("Add", { kind: "org" })}
        >
          <List
            items={session.orgs}
            id={(o) => o.id}
            title="Name"
            name={(o) => o.name}
            onOpen={(o) => () => setEditing({ kind: "org", org: o })}
          />
        </Section>
      )}

      {editing?.kind === "invite" && (
        <MemberForm act={act} onClose={close} onSaved={saved(members.reload)} />
      )}
      {editing?.kind === "member" && (
        <MemberForm
          member={editing.member}
          keys={(keys.data?.keys ?? []).filter(
            (k) => k.member === editing.member.id,
          )}
          act={act}
          onClose={close}
          onSaved={saved(() => {
            members.reload();
            keys.reload();
          })}
        />
      )}
      {editing?.kind === "withdraw" && (
        <FormDialog
          title="Withdraw invitation?"
          save="Withdraw"
          danger
          act={act}
          action={() => api.removeInvitation(editing.invitation.id)}
          onClose={close}
          onSaved={saved(members.reload)}
        >
          <Text>
            <strong>{editing.invitation.email}</strong> can no longer join{" "}
            {org.name}.
          </Text>
        </FormDialog>
      )}
      {editing?.kind === "key" && (
        <KeyForm act={act} onClose={saved(keys.reload)} />
      )}
      {editing?.kind === "remove-key" && (
        <FormDialog
          title="Remove API key?"
          save="Remove key"
          danger
          act={act}
          action={() => api.removeKey(editing.apiKey.id)}
          onClose={close}
          onSaved={saved(keys.reload)}
        >
          <Text>
            Programs that use <strong>{editing.apiKey.name}</strong> lose access
            at once.
          </Text>
        </FormDialog>
      )}
      {editing?.kind === "org" && (
        <OrgForm
          org={editing.org}
          act={act}
          onClose={close}
          onSaved={saved(onOrgsChanged)}
        />
      )}
    </>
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
    <Radio.Group
      label="Role"
      value={String(role)}
      onChange={(value) => onChange(Number(value))}
    >
      <Stack gap="sm" mt="xs">
        {roles.map(([value, name, explanation]) => (
          <Radio
            key={value}
            value={String(value)}
            label={name}
            description={explanation}
          />
        ))}
      </Stack>
    </Radio.Group>
  );
}

function MemberForm({
  member,
  keys = [],
  act,
  onClose,
  onSaved,
}: {
  member?: Member;
  /** Those they created. */
  keys?: ApiKey[];
  act: Act;
  onClose: () => void;
  onSaved: () => void;
}) {
  const [email, setEmail] = useState(member?.email ?? "");
  const [role, setRole] = useState(member?.role ?? Role.EDITOR);
  const [removeKeys, setRemoveKeys] = useState(false);
  return (
    <FormDialog
      title={member ? member.email || member.name : "Allow someone"}
      save={member ? "Save" : "Allow"}
      act={act}
      action={() => api.saveMember(email, role)}
      onClose={onClose}
      onSaved={onSaved}
      remove={
        member && { action: () => api.removeMember(member.id, removeKeys) }
      }
    >
      {!member && (
        <TextInput
          label="Email address of the account"
          type="email"
          required
          autoComplete="off"
          value={email}
          onChange={(e) => setEmail(e.target.value)}
        />
      )}
      <RoleField role={role} roles={ROLES} onChange={setRole} />
      {keys.length > 0 && (
        <Checkbox
          label="If I remove them, also remove the API keys they created"
          description={`Otherwise, these keep working: ${keys.map((k) => k.name).join(", ")}`}
          checked={removeKeys}
          onChange={(e) => setRemoveKeys(e.target.checked)}
        />
      )}
    </FormDialog>
  );
}

function KeyForm({ act, onClose }: { act: Act; onClose: () => void }) {
  const [name, setName] = useState("");
  const [role, setRole] = useState(Role.VIEWER);
  const [expires, setExpires] = useState("365");
  const [key, setKey] = useState("");
  if (key)
    return (
      <Dialog title={`Key ${name}`} kind="wide" onClose={onClose}>
        <Text>Copy the key now, it is shown only once.</Text>
        <Code label="API key" text={key} />
        <Text>To try it out:</Text>
        <Code
          label="Example"
          text={`curl -H "Authorization: Bearer ${key}" -H "Accept: application/json" ${location.origin}/api/overview`}
        />
        <Actions>
          <Button onClick={onClose}>Done</Button>
        </Actions>
      </Dialog>
    );
  return (
    <FormDialog
      title="Add API key"
      save="Create key"
      act={act}
      action={async () => {
        setKey((await api.addKey(name, role, Number(expires))).key);
      }}
      onClose={onClose}
      onSaved={() => {}}
    >
      <TextInput
        label="Name"
        required
        maxLength={64}
        placeholder="Backup script"
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
      <RoleField role={role} roles={ROLES.slice(0, 2)} onChange={setRole} />
      <NativeSelect
        label="Expires"
        value={expires}
        onChange={(e) => setExpires(e.target.value)}
        data={EXPIRY}
      />
    </FormDialog>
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
    <FormDialog
      title={org ? org.name : "Add organization"}
      save={org ? "Save" : "Add"}
      act={act}
      action={() => (org ? api.renameOrg(org.id, name) : api.addOrg(name))}
      onClose={onClose}
      onSaved={onSaved}
      remove={org && { action: () => api.removeOrg(org.id) }}
    >
      <TextInput
        label="Name"
        required
        maxLength={64}
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
    </FormDialog>
  );
}
