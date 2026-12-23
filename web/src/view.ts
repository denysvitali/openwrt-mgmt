import { useSyncExternalStore } from "react";

/**
 * The view is in the URL's hash, so reload and the back button work. The
 * parameters after it are filters, or the organization a link is about.
 */
export function parse(hash: string) {
  const [, path, page, id, tab, query] =
    /^(#(routers|clients|sites|settings)(?:\/(\d+)(?:\/([a-z]+))?)?)(?:\?(.*))?$/.exec(
      hash,
    ) ?? [];
  if (!path) return undefined;
  return {
    path,
    page: page as "routers" | "clients" | "sites" | "settings",
    id: id ? BigInt(id) : undefined,
    tab: tab ?? "",
    params: new URLSearchParams(query),
  };
}

const current = () =>
  parse(location.hash) ?? {
    path: "#routers",
    page: "routers" as const,
    id: undefined,
    tab: "",
    params: new URLSearchParams(),
  };

export function useView() {
  useSyncExternalStore(
    (changed) => {
      addEventListener("hashchange", changed);
      return () => removeEventListener("hashchange", changed);
    },
    () => location.hash,
  );
  return current();
}

/** Changes parameters of this view, for the back button too. Empty ones go. */
export function setParams(changes: Record<string, string>) {
  const { path, params } = current();
  for (const [name, value] of Object.entries(changes))
    if (value) params.set(name, value);
    else params.delete(name);
  const query = params.size ? `?${params}` : "";
  history.replaceState(history.state, "", path + query);
  dispatchEvent(new Event("hashchange"));
}

const TARGET = "target";

/** Google sends the browser back without the hash, so it waits here. */
export const keepTarget = () => sessionStorage.setItem(TARGET, location.hash);

/** Goes on to where someone wanted to go before they had to log in. */
export function restoreTarget() {
  const target = sessionStorage.getItem(TARGET) ?? "";
  sessionStorage.removeItem(TARGET);
  // Nothing but a view, so that this cannot lead to another website.
  if (!location.hash && parse(target))
    history.replaceState(null, "", location.search + target);
}
