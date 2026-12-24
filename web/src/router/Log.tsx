import { Button, Checkbox, Group, Text, TextInput } from "@mantine/core";
import { IconSearch } from "@tabler/icons-react";
import { useState } from "react";
import type { Device } from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import { Loading } from "../App";
import * as api from "../api";
import { Code, Dialog, ErrorNotice, useLoad } from "../ui";

/** Such as "daemon.err". */
const PROBLEM = /\.(warn|err|crit|alert|emerg)\b/;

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
  const [search, setSearch] = useState("");
  const [onlyProblems, setOnlyProblems] = useState(false);
  const show = (label: string, lines: string[]) => {
    const wanted = lines.filter(
      (l) =>
        l.toLowerCase().includes(search.trim().toLowerCase()) &&
        (!onlyProblems || PROBLEM.test(l)),
    );
    const isPart = wanted.length < lines.length;
    return (
      <Code
        label={`${label}${isPart ? ` (${wanted.length} of ${lines.length} lines)` : ""}`}
        text={
          wanted.toReversed().join("\n") ||
          (isPart ? "No line fits." : "It is empty.")
        }
      />
    );
  };
  return (
    <Dialog title="System log" kind="wide" onClose={onClose}>
      <Text c="dimmed" size="sm">
        The router only has it in memory, so it starts over when the router
        does. The newest lines come first.
      </Text>
      <Group gap="sm">
        <TextInput
          flex="1 1 200px"
          aria-label="Search the log"
          placeholder="Search"
          leftSection={<IconSearch size={16} />}
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
        <Checkbox
          label="Only warnings and errors"
          checked={onlyProblems}
          onChange={(e) => setOnlyProblems(e.target.checked)}
        />
        <Button variant="default" onClick={reload}>
          Load again
        </Button>
      </Group>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {data &&
        data.beforeRevert.length > 0 &&
        show(
          `Before it went back from revision ${data.revertedRevision}`,
          data.beforeRevert,
        )}
      {data ? show("Now", data.lines) : !error && <Loading />}
    </Dialog>
  );
}
