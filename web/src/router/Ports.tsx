import { Group, Text } from "@mantine/core";
import type {
  NetworkDevice,
  Report,
} from "../../gen/openwrt_mgmt/agent/v1/agent_pb";
import { linkSpeed } from "../format";
import { Section, Status } from "../ui";

/** The rest is made of software or radio waves. */
const VIRTUAL =
  /[.@]|^(phy|wlan|ap|br-|tailscale|tun|tap|ppp|wg|ifb|teql|sit|gre)/;

/** Slow links are often a bad cable, so they stand out. */
const GRADES = {
  fast: ["brand", "Faster than 1 Gbit/s"],
  normal: ["green", "1 Gbit/s"],
  slow: ["orange", "Slower, maybe because of the cable"],
  none: ["gray", "Empty"],
} as const;

function grade({ carrier, speed }: NetworkDevice): keyof typeof GRADES {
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
  // An access point has no line of its own.
  const internet = ports.filter((d) => d.name === report.uplinkDevice);
  const others = ports.filter((d) => !internet.includes(d));
  const grades = Object.entries(GRADES).filter(([name]) =>
    ports.some((d) => name !== "none" && d.speed > 0 && grade(d) === name),
  );
  return (
    <Section title="Ports">
      <div className="ports">
        {[internet, others].map(
          (group) =>
            group.length > 0 && (
              <div
                key={group === internet ? "internet" : "others"}
                className="port-group"
              >
                {group.map((port) => (
                  <Port
                    key={port.name}
                    port={port}
                    isInternet={group === internet}
                  />
                ))}
              </div>
            ),
        )}
      </div>
      <Group gap="0 var(--mantine-spacing-md)" c="dimmed">
        {grades.map(([name, [color, label]]) => (
          <Status key={name} color={color}>
            {label}
          </Status>
        ))}
      </Group>
    </Section>
  );
}

const Port = ({
  port,
  isInternet,
}: {
  port: NetworkDevice;
  isInternet: boolean;
}) => (
  <div className="port" data-grade={grade(port)}>
    <svg viewBox="0 0 40 34" aria-hidden="true">
      <rect className="port-case" width="40" height="34" rx="4" />
      <path className="port-hole" d="M7 7h26v14h-5v4h-4v3h-8v-3h-4v-4H7Z" />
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
    {isInternet && (
      <Text size="xs" c="dimmed">
        Internet
      </Text>
    )}
  </div>
);
