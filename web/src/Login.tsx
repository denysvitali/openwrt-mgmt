import { type SubmitEvent, useEffect, useId, useRef, useState } from "react";
import { LoginMethod } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import "./Login.css";
import { ErrorNotice } from "./ui";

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
  return method === LoginMethod.GOOGLE ? (
    <GoogleLogin />
  ) : (
    <PasswordLogin onDone={onDone} />
  );
}

function Header() {
  return (
    <header>
      <img src="/icon.svg" alt="" width="48" height="48" />
      <h1>openwrt-mgmt</h1>
      <p className="muted">Log in to manage your routers</p>
    </header>
  );
}

function GoogleLogin() {
  // Set by the server when it sends the browser back here.
  const [reason] = useState(
    () => new URLSearchParams(location.search).get("login") ?? "",
  );
  useEffect(() => {
    if (location.search) history.replaceState(null, "", "/");
  }, []);
  return (
    <main className="login">
      <div className="login-card card">
        <Header />
        {reason && (
          <ErrorNotice>{REASONS[reason] ?? REASONS.failed}</ErrorNotice>
        )}
        <a className="button primary" href="/api/login/google">
          Sign in with Google
        </a>
      </div>
    </main>
  );
}

function PasswordLogin({ onDone }: { onDone: () => void }) {
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [visible, setVisible] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const inputId = useId();
  const errorId = useId();

  useEffect(() => input.current?.focus(), []);

  async function submit(event: SubmitEvent) {
    event.preventDefault();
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
    <main className="login">
      <form className="login-card card" onSubmit={submit}>
        <Header />
        {/* Password managers want a username to save the password under. */}
        <input
          className="visually-hidden"
          name="username"
          autoComplete="username"
          value="admin"
          readOnly
          tabIndex={-1}
          aria-hidden="true"
        />
        <div className="field">
          <label htmlFor={inputId}>Password</label>
          <div className="login-password">
            <input
              ref={input}
              id={inputId}
              className="input"
              name="password"
              type={visible ? "text" : "password"}
              autoComplete="current-password"
              autoCapitalize="none"
              spellCheck={false}
              required
              aria-invalid={error !== ""}
              aria-describedby={error ? errorId : undefined}
              onChange={() => setError("")}
            />
            <button
              type="button"
              className="button ghost"
              aria-label={visible ? "Hide password" : "Show password"}
              onClick={() => setVisible(!visible)}
            >
              {visible ? "Hide" : "Show"}
            </button>
          </div>
        </div>
        {error && (
          <div id={errorId}>
            <ErrorNotice>{error}</ErrorNotice>
          </div>
        )}
        <button type="submit" className="button primary" disabled={busy}>
          {busy && <span className="login-spinner" />}
          {busy ? "Logging in…" : "Log in"}
        </button>
      </form>
    </main>
  );
}
