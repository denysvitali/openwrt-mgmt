import { VisuallyHidden } from "@mantine/core";
import { useEffect, useState } from "react";

let waiting: string[] = [];
let wake: (() => void) | undefined;

/** Tells screen readers what an action did, where others can see it. */
export function announce(text: string) {
  waiting.push(text);
  wake?.();
}

/** Shows a text and announces it when it is new, not each time it is drawn. */
export function News({
  text,
  said = text,
}: {
  text: string;
  /** What is announced instead, for example without the time that is left. */
  said?: string;
}) {
  useEffect(() => {
    if (said) announce(said);
  }, [said]);
  return text;
}

/** Always on the page, as many screen readers miss what appears with its text. */
export function Announcer() {
  const [text, setText] = useState("");
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    wake = () => {
      clearTimeout(timer);
      // The same text again would be no change.
      setText("");
      timer = setTimeout(() => {
        setText(waiting.join(". "));
        waiting = [];
        // Nobody should find old news here.
        timer = setTimeout(() => setText(""), 10_000);
      }, 150);
    };
    if (waiting.length > 0) wake();
    return () => {
      clearTimeout(timer);
      wake = undefined;
    };
  }, []);
  return (
    <VisuallyHidden role="status" data-announcer>
      {text}
    </VisuallyHidden>
  );
}
