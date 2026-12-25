import { MantineProvider } from "@mantine/core";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { Announcer } from "./announce";
import { Crash } from "./Crash";
import { theme } from "./theme";
import { restoreTarget } from "./view";
import "@mantine/core/styles.css";
import "./style.css";

restoreTarget();
createRoot(document.getElementById("root") as HTMLElement).render(
  <StrictMode>
    <MantineProvider theme={theme} defaultColorScheme="auto">
      <Announcer />
      <Crash>
        <App />
      </Crash>
    </MantineProvider>
  </StrictMode>,
);
