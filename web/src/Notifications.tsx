import { Button, Group, NativeSelect, Text, TextInput } from "@mantine/core";
import { useState } from "react";
import { WebhookFormat } from "../gen/openwrt_mgmt/settings/v1/settings_pb";
import type { Act } from "./App";
import * as api from "./api";
import {
  Actions,
  Code,
  Dialog,
  ErrorNotice,
  FormDialog,
  Section,
  Status,
  useAction,
  useLoad,
} from "./ui";

const FORMATS = [
  {
    format: WebhookFormat.NTFY,
    name: "ntfy",
    example: "https://ntfy.sh/a-topic-that-nobody-guesses",
    about: "The address of a topic",
  },
  {
    format: WebhookFormat.SLACK,
    name: "Slack",
    example: "https://hooks.slack.com/services/...",
    about: "From an app with incoming webhooks",
  },
  {
    format: WebhookFormat.DISCORD,
    name: "Discord",
    example: "https://discord.com/api/webhooks/...",
    about: "From the settings of a channel, under Integrations",
  },
  {
    format: WebhookFormat.JSON,
    name: "Another program",
    example: "https://example.com/hook",
    about: "Gets JSON, signed like the webhooks of GitHub",
  },
];

/** Where messages about problems go. Only for admins of the org. */
export function Notifications({ act }: { act: Act }) {
  const { data, error, reload } = useLoad(api.webhook, []);
  const [editing, setEditing] = useState(false);
  const [tested, setTested] = useState(false);
  const test = useAction();
  const current = FORMATS.find((f) => f.format === data?.format);
  return (
    <Section
      title="Notifications"
      about="A message when a router is offline, hot, full or losing packets, or when a change or an update needs attention, and another one when that is over. What is wrong already is left out."
      action={
        data && (
          <Button
            variant="light"
            style={{ flexShrink: 0 }}
            onClick={() => setEditing(true)}
          >
            {current ? "Change" : "Set up"}
          </Button>
        )
      }
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {current && (
        <Group justify="space-between" gap="sm">
          {data?.problem ? (
            <Status color="red">
              {current.name}: {data.problem}
            </Status>
          ) : (
            <Status color="green">
              {current.name}
              {tested && ": the test was sent"}
            </Status>
          )}
          <Button
            variant="default"
            loading={test.busy}
            onClick={async () => {
              setTested(false);
              if (await test.run(() => act(api.testWebhook))) {
                setTested(true);
                reload();
              }
            }}
          >
            Send a test
          </Button>
        </Group>
      )}
      {test.error && <ErrorNotice>{test.error}</ErrorNotice>}
      {editing && (
        <WebhookForm
          format={current?.format}
          act={act}
          onClose={() => setEditing(false)}
          onSaved={() => {
            setEditing(false);
            setTested(false);
            reload();
          }}
        />
      )}
    </Section>
  );
}

function WebhookForm({
  format: before,
  act,
  onClose,
  onSaved,
}: {
  format?: WebhookFormat;
  act: Act;
  onClose: () => void;
  onSaved: () => void;
}) {
  const [format, setFormat] = useState(before ?? WebhookFormat.NTFY);
  const [url, setUrl] = useState("");
  const [secret, setSecret] = useState("");
  const chosen = FORMATS.find((f) => f.format === format);
  if (secret)
    return (
      <Dialog title="Signature" kind="wide" onClose={onSaved}>
        <Text>
          Each message has the header X-Hub-Signature-256: the HMAC of its body,
          with this secret as the key. Copy it now, it is shown only once.
        </Text>
        <Code label="Secret" text={secret} />
        <Actions>
          <Button onClick={onSaved}>Done</Button>
        </Actions>
      </Dialog>
    );
  return (
    <FormDialog
      title="Notifications"
      act={act}
      action={async () => {
        const saved = await api.saveWebhook(format, url);
        if (saved.secret) setSecret(saved.secret);
        else onSaved();
      }}
      onClose={onClose}
      onSaved={() => {}}
      remove={
        before
          ? {
              label: "Turn off",
              action: async () => {
                await api.removeWebhook();
                onSaved();
              },
            }
          : undefined
      }
    >
      <NativeSelect
        label="Send to"
        value={format}
        onChange={(e) => setFormat(Number(e.target.value))}
        data={FORMATS.map((f) => ({ value: String(f.format), label: f.name }))}
      />
      <TextInput
        label="Address"
        description={chosen?.about}
        type="url"
        required
        maxLength={1000}
        autoComplete="off"
        placeholder={chosen?.example}
        value={url}
        onChange={(e) => setUrl(e.target.value)}
      />
      <Text size="sm" c="dimmed">
        It has to be on the internet and start with https://.
        {before
          ? " The address in use is not shown. A new one replaces it."
          : " Nobody gets to see it after this."}
      </Text>
    </FormDialog>
  );
}
