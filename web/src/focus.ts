import { useEffect } from "react";

const PLACES = "[role=dialog], [role=tabpanel], main";

/**
 * Whoever uses a keyboard would start at the top of the page once the button
 * they pressed goes away, for example as its row is gone. This goes on with the
 * place it was in.
 */
export function useKeptFocus() {
  useEffect(() => {
    let last: Element | undefined;
    let places: Element[] = [];
    let timer: ReturnType<typeof setTimeout> | undefined;
    function onFocus({ target }: FocusEvent) {
      if (!(target instanceof Element)) return;
      last = target;
      places = [];
      let place = target.closest(PLACES);
      while (place) {
        places.push(place);
        place = place.parentElement?.closest(PLACES) ?? null;
      }
    }
    // Someone who points at things does not need it.
    const onPointer = () => {
      last = undefined;
    };
    function restore() {
      if (!last || last.isConnected || document.activeElement !== document.body)
        return;
      last = undefined;
      const place =
        places.find((p) => p.isConnected) ?? document.querySelector("main");
      if (!(place instanceof HTMLElement)) return;
      if (!place.hasAttribute("tabindex")) place.tabIndex = -1;
      place.focus({ preventScroll: true });
    }
    const observer = new MutationObserver(() => {
      if (!last || last.isConnected) return;
      // A dialog that closes gives the focus back by itself.
      clearTimeout(timer);
      timer = setTimeout(restore, 50);
    });
    observer.observe(document.body, { childList: true, subtree: true });
    document.addEventListener("focusin", onFocus);
    document.addEventListener("pointerdown", onPointer);
    return () => {
      clearTimeout(timer);
      observer.disconnect();
      document.removeEventListener("focusin", onFocus);
      document.removeEventListener("pointerdown", onPointer);
    };
  }, []);
}

/** What gets the focus once a dialog closes. */
export function openerOf(element: Element | null) {
  // An item of a menu is gone by then, but not the button of the menu.
  const menu = element?.closest("[role=menu]");
  return menu
    ? document.querySelector(`[aria-controls="${menu.id}"]`)
    : element;
}
