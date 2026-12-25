import {
  Alert,
  Badge,
  Button,
  Checkbox,
  Group,
  Stack,
  Text,
} from "@mantine/core";
import { IconDownload } from "@tabler/icons-react";
import { type ReactNode, useState } from "react";
import {
  type FirmwareStatus,
  FirmwareStep,
} from "../gen/openwrt_mgmt/agent/v1/agent_pb";
import type { Device } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import { News } from "./announce";
import * as api from "./api";
import {
  ErrorNotice,
  FormDialog,
  nameOf,
  Section,
  Status,
  useAction,
} from "./ui";

const RUNNING: Partial<Record<FirmwareStep, string>> = {
  [FirmwareStep.ASKING]: "Asking what is new…",
  [FirmwareStep.BUILDING]:
    "OpenWrt builds an image for this router. This takes a few minutes.",
  [FirmwareStep.DOWNLOADING]: "The router downloads the image…",
  [FirmwareStep.CHECKING]: "The router checks the image…",
  [FirmwareStep.INSTALLING]: "The router writes the image and restarts…",
  [FirmwareStep.RESTORING]:
    "OpenWrt was upgraded. The router moves it to its disk, restarts once more, and installs the other packages again…",
};

export function OpenwrtBadge({ device }: { device: Device }) {
  if (!device.openwrtUpgrade) return null;
  return device.openwrtSilent ? (
    <Badge color="red">Did not come back after the upgrade</Badge>
  ) : (
    <Badge color="blue">Upgrading OpenWrt…</Badge>
  );
}

/** While it runs, and if the router is gone since. */
export function OpenwrtNotice({ device }: { device: Device }) {
  const { openwrtUpgrade, openwrtSilent } = device;
  if (!openwrtUpgrade) return null;
  return (
    <Alert
      color={openwrtSilent ? "red" : "blue"}
      icon={<IconDownload size={20} />}
      title={
        <News
          text={
            openwrtSilent
              ? `Did not come back after the upgrade to OpenWrt ${openwrtUpgrade}`
              : `Upgrading to OpenWrt ${openwrtUpgrade}`
          }
        />
      }
    >
      <Text size="sm">
        {openwrtSilent
          ? "Maybe it only has no internet. If not, someone has to go there: turn it off and on, and if that does not help, use the recovery of its manufacturer. Do not upgrade others like it until you know why."
          : "The router is offline for a few minutes. Do not turn it off. Changes to its config wait until it is back."}
      </Text>
    </Alert>
  );
}

export function Openwrt({
  device,
  status,
  problem,
  others,
  act,
}: {
  device: Device;
  /** Unset if its agent is too old. */
  status?: FirmwareStatus;
  /** Why it cannot be upgraded from here, or empty. */
  problem: string;
  /** Whether another router is gone since its upgrade. */
  others: boolean;
  act: Act;
}) {
  const { busy, error, run } = useAction();
  const [installing, setInstalling] = useState(false);
  const step = status?.step ?? FirmwareStep.UNSPECIFIED;
  const running = RUNNING[step];
  const ready = step === FirmwareStep.READY;
  return (
    <Section
      title={`OpenWrt ${device.openwrtRelease}`}
      about="Looking for a newer version changes nothing on the router. OpenWrt's build service learns its address, model, version and packages."
      action={
        !running &&
        !problem &&
        status && (
          <Group className="edits" gap="xs">
            <Button
              variant="default"
              loading={busy}
              disabled={!device.online || !!device.openwrtUpgrade}
              onClick={() => run(() => act(() => api.findOpenwrt(device.id)))}
            >
              {step === FirmwareStep.UNSPECIFIED
                ? "Look for upgrades"
                : "Look again"}
            </Button>
            {ready && (
              <Button
                disabled={!device.online || !!device.openwrtUpgrade}
                onClick={() => setInstalling(true)}
              >
                Upgrade
              </Button>
            )}
          </Group>
        )
      }
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {status?.failure && <ErrorNotice>{status.failure}</ErrorNotice>}
      {!status && (
        <Text size="sm">
          {device.online
            ? "This needs a newer agent."
            : "The router is offline."}
        </Text>
      )}
      {running && (
        <Text size="sm" role="status">
          {running}
        </Text>
      )}
      {step === FirmwareStep.NEWEST && (
        <Status color="green">The newest version of its release line</Status>
      )}
      {status && problem && <Status color="yellow">{problem}</Status>}
      {status && ready && !problem && (
        <>
          <Status color="blue">
            {`OpenWrt ${status.version} is ready for this router`}
          </Status>
          <Differences status={status} />
        </>
      )}
      {status && installing && !problem && (
        <Install
          {...{ device, status, others, act }}
          onClose={() => setInstalling(false)}
        />
      )}
    </Section>
  );
}

function Differences({ status }: { status: FirmwareStatus }) {
  const { missing, without, later } = status;
  return (
    <>
      {missing.length > 0 && (
        <Packages names={missing}>
          OpenWrt does not have these packages of the router. They will be gone:
        </Packages>
      )}
      {later.length > 0 && (
        <Packages names={later}>
          This router keeps programs on a disk. It starts without the disk
          first, moves the new system there, and installs these again:
        </Packages>
      )}
      {without.length > 0 && (
        <Packages names={without}>
          Images for this model usually have these too. This router does not, so
          neither will the new one:
        </Packages>
      )}
    </>
  );
}

const Packages = ({
  names,
  children,
}: {
  names: string[];
  children: ReactNode;
}) => (
  <Text size="sm">
    {children} <b>{names.join(", ")}</b>
  </Text>
);

function Install({
  device,
  status,
  others,
  act,
  onClose,
}: {
  device: Device;
  status: FirmwareStatus;
  others: boolean;
  act: Act;
  onClose: () => void;
}) {
  // What an admin has seen, also if the router finds something else meanwhile.
  const [{ version, image }] = useState(status);
  return (
    <FormDialog
      title={`Upgrade to OpenWrt ${version}?`}
      save="Upgrade"
      danger
      act={act}
      action={() => api.installOpenwrt(device.id, version, image)}
      onClose={onClose}
      onSaved={onClose}
    >
      <Stack gap="sm">
        <Text fw={600}>There is no way back.</Text>
        <Text size="sm">
          If the new version does not start, or the power fails meanwhile,
          someone has to go to {nameOf(device)} and recover it by hand. Have a
          way to reach it, and a backup.
        </Text>
        <Text size="sm">
          Everyone who uses it is offline for a few minutes. It keeps its
          settings and this agent, but not files that OpenWrt does not know as
          settings.
        </Text>
        <Differences status={status} />
        {others && (
          <Text size="sm" c="red" fw={600}>
            Another router did not come back after its upgrade. Find out why
            first.
          </Text>
        )}
        <Checkbox required label="Someone can go there if it does not return" />
      </Stack>
    </FormDialog>
  );
}
