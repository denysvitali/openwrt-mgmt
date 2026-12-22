import { type SubmitEvent, useEffect, useId, useRef, useState } from "react";
import * as api from "./api";
import "./Login.css";
import { ErrorNotice } from "./ui";

export function Login({ onDone }: { onDone: () => void }) {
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
        <header>
          <img src="/icon.svg" alt="" width="48" height="48" />
          <h1>openwrt-mgmt</h1>
          <p className="muted">Log in to manage your routers</p>
        </header>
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
