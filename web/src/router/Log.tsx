import { Button, Text } from "@mantine/core";
import type { Device } from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import { Loading } from "../App";
import * as api from "../api";
import { Code, Dialog, ErrorNotice, useLoad } from "../ui";

const newestFirst = (lines: string[]) => lines.toReversed().join("\n");

/** The end of the router's own log, which only the router keeps. */
export function Log({
  device,
  onClose,
}: {
  device: Device;
  onClose: () => void;
}) {
  const { data, error, reload } = useLoad(
    () => api.systemLog(device.id),
    [device.id],
  );
  return (
    <Dialog title="System log" kind="wide" onClose={onClose}>
      <Text c="dimmed" size="sm">
        The router only has it in memory, so it starts over when the router
        does. The newest lines come first.
      </Text>
      <Button variant="default" onClick={reload}>
        Load again
      </Button>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {data && data.beforeRevert.length > 0 && (
        <Code
          label={`Before it went back from revision ${data.revertedRevision}`}
          text={newestFirst(data.beforeRevert)}
        />
      )}
      {data ? (
        <Code label="Now" text={newestFirst(data.lines) || "It is empty."} />
      ) : (
        !error && <Loading />
      )}
    </Dialog>
  );
}
