import {
  Button,
  Card,
  Center,
  PasswordInput,
  Stack,
  Text,
  Title,
} from "@mantine/core";
import { IconBrandGoogle } from "@tabler/icons-react";
import { type SubmitEvent, useEffect, useRef, useState } from "react";
import { LoginMethod } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import { ErrorNotice } from "./ui";
import { keepTarget } from "./view";

const REASONS: Record<string, string> = {
  refused:
    "This Google account has no access. Ask an admin to allow its address.",
  failed: "Logging in with Google did not work. Try again.",
};

export function Login({
  method,
  onDone,
}: {
  method: LoginMethod;
  onDone: () => void;
}) {
  return (
    <Center component="main" mih="100dvh" p="md">
      <Card w="100%" maw={360} padding="xl" shadow="sm">
        <Stack gap="lg">
          <Stack gap={6} align="center">
            <img src="/icon.svg" alt="" width="48" height="48" />
            <Title order={1} size="xl" mt="xs">
              openwrt-mgmt
            </Title>
            <Text c="dimmed" size="sm">
              Log in to manage your routers
            </Text>
          </Stack>
          {method === LoginMethod.GOOGLE ? (
            <GoogleLogin />
          ) : (
            <PasswordLogin onDone={onDone} />
          )}
        </Stack>
      </Card>
    </Center>
  );
}

function GoogleLogin() {
  // Set by the server when it sends the browser back here.
  const [reason] = useState(
    () => new URLSearchParams(location.search).get("login") ?? "",
  );
  useEffect(() => {
    if (location.search) history.replaceState(null, "", `/${location.hash}`);
  }, []);
  return (
    <>
      {reason && <ErrorNotice>{REASONS[reason] ?? REASONS.failed}</ErrorNotice>}
      <Button
        component="a"
        size="md"
        href="/api/login/google"
        onClick={keepTarget}
        leftSection={<IconBrandGoogle size={18} />}
      >
        Sign in with Google
      </Button>
    </>
  );
}

function PasswordLogin({ onDone }: { onDone: () => void }) {
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [visible, setVisible] = useState(false);
  const input = useRef<HTMLInputElement>(null);

  useEffect(() => input.current?.focus(), []);

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    setError("");
    // Browsers may remember what was typed into a plain text field.
    setVisible(false);
    try {
      await api.login(input.current?.value ?? "");
      onDone();
    } catch (e) {
      setError((e as Error).message);
      setBusy(false);
      input.current?.focus();
      if (e instanceof api.LoggedOut) input.current?.select();
    }
  }

  return (
    <form onSubmit={submit}>
      <Stack>
        {/* Password managers want a username to save the password under. */}
        <input
          name="username"
          autoComplete="username"
          value="admin"
          readOnly
          hidden
        />
        <PasswordInput
          ref={input}
          label="Password"
          size="md"
          name="password"
          autoComplete="current-password"
          autoCapitalize="none"
          spellCheck={false}
          required
          withAsterisk={false}
          visible={visible}
          onVisibilityChange={setVisible}
          visibilityToggleButtonProps={{
            "aria-label": visible ? "Hide password" : "Show password",
          }}
          error={error}
          onChange={() => setError("")}
        />
        <Button type="submit" size="md" loading={busy}>
          Log in
        </Button>
      </Stack>
    </form>
  );
}
