import { useEffect, useRef } from "react";

/**
 * While a dialog is open, there is one more entry in the browser's history. The
 * back button takes that one, and closes the dialog instead of leaving the page.
 */
const ENTRY = "dialog";
const dialogs: (() => void)[] = [];
let leaving = false;

/** Adds or removes the entry. Later, as one dialog may follow another. */
const settle = () =>
  setTimeout(() => {
    if (leaving) return;
    const there = history.state === ENTRY;
    if (dialogs.length > 0 && !there) history.pushState(ENTRY, "");
    if (dialogs.length === 0 && there) {
      leaving = true;
      history.back();
    }
  });

addEventListener("popstate", () => {
  if (leaving) leaving = false;
  else if (history.state !== ENTRY) dialogs.at(-1)?.();
  settle();
});
addEventListener("hashchange", () => {
  // A link led away from what the dialogs are about.
  for (const close of [...dialogs]) close();
  settle();
});
// A reload closes them too, but leaves the entry.
settle();

/** What the back button does while this is on the screen. */
export function useBackButton(close: () => void) {
  const latest = useRef(close);
  latest.current = close;
  useEffect(() => {
    const onBack = () => latest.current();
    dialogs.push(onBack);
    settle();
    return () => {
      dialogs.splice(dialogs.indexOf(onBack), 1);
      settle();
    };
  }, []);
}
