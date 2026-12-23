import { Group, Text } from "@mantine/core";
import { IconNetwork, IconNetworkOff } from "@tabler/icons-react";
import type { Report } from "../../gen/openwrt_mgmt/agent/v1/agent_pb";
import { linkSpeed } from "../format";
import { Section } from "../ui";

/** The rest is made of software or radio waves. */
const VIRTUAL =
  /[.@]|^(phy|wlan|ap|br-|tailscale|tun|tap|ppp|wg|ifb|teql|sit|gre)/;

/** What is plugged in, like the back of the router. */
export function Ports({ report }: { report: Report }) {
  const devices = report.devices.filter(
    (d) => !d.members.length && !VIRTUAL.test(d.name),
  );
  // The processor's end of a built-in switch is not a socket.
  const used = [report.uplinkDevice, ...report.interfaces.map((i) => i.device)];
  const sockets = devices.filter(
    (d) => !/^eth\d+$/.test(d.name) || used.includes(d.name),
  );
  const ports = sockets.some((d) => /^lan/.test(d.name)) ? sockets : devices;
  if (ports.length === 0) return null;
  return (
    <Section title="Ports">
      <Group gap="xs">
        {ports.map((port) => (
          <div
            key={port.name}
            className="port"
            data-up={port.carrier || undefined}
          >
            {port.carrier ? (
              <IconNetwork size={24} stroke={1.5} />
            ) : (
              <IconNetworkOff size={24} stroke={1.5} />
            )}
            <Text size="sm" fw={600}>
              {port.name}
            </Text>
            <Text size="xs">
              {port.carrier
                ? port.speed
                  ? linkSpeed(port.speed)
                  : "Connected"
                : "Empty"}
            </Text>
          </div>
        ))}
      </Group>
    </Section>
  );
}
