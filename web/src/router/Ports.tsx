import { Group, Text } from "@mantine/core";
import type {
  NetworkDevice,
  Report,
} from "../../gen/openwrt_mgmt/agent/v1/agent_pb";
import { linkSpeed } from "../format";
import { Section } from "../ui";

/** The rest is made of software or radio waves. */
const VIRTUAL =
  /[.@]|^(phy|wlan|ap|br-|tailscale|tun|tap|ppp|wg|ifb|teql|sit|gre)/;

/** Slow links are often a bad cable, so they stand out. */
function grade({ carrier, speed }: NetworkDevice) {
  if (!carrier) return "none";
  if (speed > 1000) return "fast";
  return speed && speed < 1000 ? "slow" : "normal";
}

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
      <Group gap="sm">
        {ports.map((port) => (
          <div key={port.name} className="port" data-speed={grade(port)}>
            <svg viewBox="0 0 40 34" aria-hidden="true">
              <rect className="port-case" width="40" height="34" rx="5" />
              <path
                className="port-hole"
                d="M7 7h26v14h-5v4h-4v3h-8v-3h-4v-4H7Z"
              />
              <path className="port-pins" d="M12 7v5m4-5v5m4-5v5m4-5v5m4-5v5" />
            </svg>
            <Text size="xs" fw={600}>
              {port.name}
            </Text>
            <Text size="xs" c="dimmed">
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
