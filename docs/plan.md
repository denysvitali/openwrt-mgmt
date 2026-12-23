# Plan

Manage OpenWrt routers across sites from one portal: Wi-Fi, networks, DHCP, health.
The rule above all others: **a config push must never strand a remote router.**

## Language: Rust, for agent and server

Same toy agent in both languages (mTLS + WebSocket + JSON), size-optimised and stripped, no UPX. Measured 2026-12-22.

| | Rust | Go 1.27 |
|---|---|---|
| aarch64 binary | 1.35 MB | 6.0 MB |
| aarch64, `xz -9e` (approximates flash use) | 0.64 MB | 1.84 MB |
| mipsel soft-float binary | 1.59 MB | 7.3 MB |
| mipsel, `xz -9e` | 0.49 MB | 1.85 MB |
| Idle RSS, connected (x86_64) | 3.3 MB | 7.6 MB |

The ARM and MIPS binaries were built but not run on a router. The real agent will be larger.

- The agent is blocking code, `rustls` + `ring`, `tungstenite`. No tokio.
- Skip UPX: squashfs/jffs2 already compress, and UPX costs RAM.
- Budget, enforced in CI: agent at most 3 MB stripped, 8 MB idle RSS.

### MIPS is a hard requirement

Both 32-bit soft-float variants are release-blocking: `mips_24kc` (big-endian, e.g. ath79) and `mipsel_24kc` (little-endian, e.g. ramips/mt7621).
Checked 2026-12-22 under QEMU's 24Kc CPU: Ed25519 signing and a TLS 1.3 connection work on both, at about 1.44 MB per binary.

- It is a tier 3 Rust target: no prebuilt std and no upstream guarantee. mise pins a stable toolchain and the build compiles std itself; upgrade it deliberately.
- All tests run natively, including the VM test on x86-64 OpenWrt. A `vX.Y.Z` tag cross-compiles every architecture and publishes if the native tests pass.
  No CI step runs a MIPS binary, so try a release on a big- and a little-endian router before rolling it out.
- No 64-bit atomics on 32-bit MIPS: no `AtomicU64` in the agent, and check new dependencies for it.
- Devices with 8 MB flash or 64 MB RAM are out of scope until measured.

## Supported OpenWrt

**25.12 only, apk only.** 24.10 was announced as unsupported after September 2026, so an ipk pipeline would be new work for a dead branch.
The portal flags anything below 25.12.7, which fixes an unauthenticated root RCE in uhttpd's `/ubus`
([GHSA-788h-w5m4-j5xv](https://github.com/openwrt/uhttpd/security/advisories/GHSA-788h-w5m4-j5xv)).

## Architecture

```
router: agent (procd) --outbound WSS--> server (axum) --> Postgres
          | UCI                            | portal
```

    proto/          protobuf messages: agent protocol and portal API
    crates/proto    Rust types generated from them
    crates/agent    router daemon
    crates/server   device endpoint, portal API, renderer, migrations
    web/            portal, a React app
    crates/e2e      fake server, OpenWrt VM test
    openwrt/        files and scripts of the router package

### The server renders, the agent stays dumb

The server turns org/site/device settings into UCI sections. The agent only knows how to apply sections, report state and roll back.
New portal features then need no agent upgrade, which matters because agents in the field always lag the server.
The protocol is protobuf. The router reports state and the server reacts to it, so a lost message never needs special handling.
Changes are additive. The agent reports its protocol version, and the server must not send fields that version does not know.

### Identity: device keys, not mTLS

1. The agent generates an Ed25519 key on first start. The private key never leaves the router.
2. Enrollment sends the public key with a short-lived, single-site token. An admin approves the device.
3. On each connect the agent signs a server nonce plus the server hostname, so another server cannot pass the answer on.

The server runs behind a reverse proxy that terminates TLS. It runs as one instance, because it keeps the live connections in memory.

mTLS would add a CA, CSRs, renewal and expiry on devices that may be offline for months, and TLS passthrough at every proxy.
Here, revoking a device is one database update. The server is authenticated by normal TLS, with an optional custom CA.
Routers often have no RTC, so the agent keeps retrying until NTP has fixed the clock.

### Applying config

rpcd's `uci apply` with rollback is not enough. It commits to flash immediately but keeps the snapshot and timer in RAM,
so a power cut before confirmation leaves the bad config in place. The agent runs its own transaction:

1. Refuse if owned sections changed locally since the last apply; report drift instead.
2. Write new and original files to flash, fsync, and mark the transaction live with one rename.
3. Move the new files into `/etc/config` and reload services. From here on, going forward or back is only renames, so a full flash cannot block a rollback.
4. Wait for services to settle, or the test would pass on the old config. Open a **new** connection to the server. An existing one can survive a config that blocks new ones.
5. Server confirms the revision: delete the marker. Deadline passes (default 120 s): restore, reload, report failure.
6. Marker found at boot: restore before the network starts.

A failed revision is refused if sent again; retrying takes a new revision. If the agent hangs, a watchdog restarts it, and it reverts on start.

The agent edits UCI files itself instead of calling `uci`. This keeps comments and foreign sections byte for byte, ignores uncommitted `uci` changes,
and lets every step be tested without a router. Syntax it does not understand is refused.

### Ownership

The agent touches only sections it created or that an admin explicitly adopted. Everything else stays under LuCI/SSH control.
Drift is computed on owned sections only. Local edits are shown in the portal, never silently overwritten.
Dropping a created section deletes it; dropping an adopted one leaves it in place.

For a site, the server creates only sections named `mg...`, and adopts only radios. `lan` and `wan` stay out of its hands: an extra network is a
bridge of its own on a VLAN of the LAN device. A radio that gets turned on would also bring up dormant networks such as the default
open "OpenWrt" one, so those are adopted too, and turned off.

### Changing a router's own config

Everything else a router has is changed by an admin, one router at a time. `DeviceSettings.edits` names a section and only the options
to change, so what someone sets up in LuCI next to them stays. They become `patch` and `remove` sections in a revision, with the same
review, test and rollback as anything else.

- Most firewall sections have no name. The router finds them by a hash of their content and gives them one (`mgx...`). If the content
  changed since, the edit is refused and the admin has to look again.
- An edit that is dropped leaves the value on the router. The server does not know what was there before.
- Reports contain the config, but options outside the policy, and passwords, only by name. The hash the portal gets leaves them out too, so
  that nobody can use it to guess a password.

### Importing

A new router often has a config that should become the site's. Importing moves its Wi-Fi, networks and fixed addresses to the site, and adds edits that
turn off the router's own ones. Both arrive in one revision, so the Wi-Fi is never there twice or not at all. What the site has already wins.
The router sends its Wi-Fi passwords only when asked during an import, never in reports.

### Tailscale

Part of a revision, but set up after the revision is confirmed, because installing it takes longer than a rollback may wait. It has a
guard of its own: after each change, a new connection to the server has to work, or it is turned off. The same happens at boot after a
power cut in the middle, and once if the server is gone for 10 minutes. It never takes DNS or an exit node from the tailnet, and never offers a shell.

### Rolling out

Saving settings changes no router. An admin reviews a diff per router and applies it; the request carries a digest of what was shown.
That creates one revision per router. The first one goes alone, preferably an online one. The others follow once it is confirmed, and
are cancelled if it fails. The server confirms a revision only if it has sent it and not replaced it since.

### Agent updates

The server asks for its own version, by number only. The agent downloads that release from GitHub, or from a mirror set on the
router, checks it against the release's checksums and refuses anything older. So a compromised server cannot supply code, and
whoever can publish releases of this repository can. The work is done by a copy of the old agent as a service of its own:

1. Put the current release on flash as a fallback. Without space for it, there is no upgrade.
2. Install the new one. Its package restarts the agent.
3. If it has not reached the server after 3 minutes, install the fallback. After a power cut, the boot script does.

Unless an admin asks for it, one router goes first. The others follow once any router works with the new version, and stay if one had to go back.

### Data model

`org -> site -> device`. Networks, SSIDs and DHCP reservations belong to a site, with per-device overrides.
Every table carries `org_id`. A request is about one org, and handlers only get ids as `SiteId` and `DeviceId`, which check that
the thing belongs to it. Queries for lists filter by org themselves. Updates of one org do not wait for or fail with another's.

- `site.settings` and `device.sealed_settings` are protobuf messages (`settings.proto`), encrypted and always edited as a whole. They are stored, so changes are additive only. `device.settings` is what older versions saved.
- `revision`: immutable rendered config per device, with its state. Doubles as the audit log.
- `device`: applied and failed revision, last seen, model, OpenWrt version, and its radios and LAN as last reported.
- Clients and leases are kept in memory for connected routers only.
- `sample`: one row per router and minute with all its measurements, kept for 30 days, about 20 MB per router. `series` says what they are.

### Measurements

The agent sends OpenTelemetry metrics (OTLP) over its connection, so they need no second login or port. The server uses its own
clock, as routers may start in the past. Counters are stored as they are and turned into rates when read. Prometheus gets the
current values for alerts.

### Portal

A React app in TypeScript, built with Vite and included in the server binary, so there is still one thing to deploy.
Its API is protobuf over plain HTTP: one schema gives both sides their types. The page polls every few seconds.
Mantine draws it, with charts of our own and no other library for routes or state. It is dense and calm like UniFi: a narrow rail of icons, tables, a panel at the side to edit, a bar for what is waiting to be applied, gray with one blue. On phones, the navigation is at the bottom, rows show their facts below the name, and dialogs fill the screen. People log in with Google, or with one password if that is not set up.

### Access

- An `invitation` is for an address, an `account` for a person, known by Google's id. Only a login with the address, after it was invited,
  turns one into a membership. Addresses get new owners, and a stranger's org can look like one's own, so whoever has an org already is asked.
- With sign-ups on, tenants are strangers who share a database: charts are limited per org, and there are generous limits on how much each can store.
- Admins of the server come from its settings, not the database, so nobody can make themselves one through the portal.
- Google's token is not checked for a signature, because the server gets it from Google itself. That avoids fetching and caching keys.
- API keys belong to an org, not a person, and can never decide who has access. Only their hash is stored.
- Sessions are in the database, so removing someone works at once.

## Security

A compromised server can reconfigure every router, so limit what it can ask for:

- No remote shell and no arbitrary exec in the protocol. Tailscale is the one thing it can have installed, from OpenWrt's own repositories.
- It could still open the firewall, ask for Wi-Fi passwords, or bring routers into a tailnet of its own. That is the price of managing these.
- The agent has its own allowlist of UCI packages **and options**. Some UCI options run scripts (firewall includes, for example), so a package allowlist alone is not enough.
- Settings and revisions contain passwords and keys. They are encrypted, with `ENCRYPTION_KEY` held outside the database, and the portal never gets the keys back, not even in diffs.
- Agents get new versions from this repository's releases, not from the server. Signing the packages would also protect against someone with access to the releases.

## Phases

Each phase ends with something usable.

**0. Prove the dangerous part.** Agent on an OpenWrt 25.12 VM and one real MIPS router, no portal.
Status: works in the VM, with 1.6 MB RSS on x86-64. Left: a real MIPS router.
Done when: a config that kills WAN reverts by itself, also after power is pulled at each step of the transaction; size and RSS are measured on the router.

**1. Enrollment and inventory.** Protocol, device keys, tokens, approval, online/offline, device list.
Status: works in CI, with the package installed, upgraded and removed on the VM. Packages are not signed until phase 3.
Done when: a new router appears after installing one package and entering one token, and reconnects after server and router restarts.

**2. Config.** SSIDs and radios first, then DHCP reservations, then networks/VLANs (the riskiest, so last). Diff preview, revisions, drift, revert.
Status: works in CI against the real agent, and the rendered networks on the VM. Left: Wi-Fi and VLANs between routers on real hardware.
Done when: a site-wide SSID change lands on all devices, and a broken one reverts and is reported.

**3. Agent upgrades and staged rollout.** One device, then all; stop on first failure. Needed before relying on this for remote sites.
Status: works on the VM, with a wrong release and a power cut. Left: a real MIPS router, and signatures.
Done when: a deliberately broken agent release stops at the first device and that device recovers.

**4. Visibility.** Clients, leases, radio stats, alerts for offline and failed applies.
Status: done, with charts of the last 30 days. Alerts are left to Prometheus.

**5. More users.** OIDC, roles per org/site, org UI, backup/restore drill, threat-model review.
Status: Google login, orgs, roles and API keys work. Left: roles per site, the restore drill.

**6. The whole router.** Its state and config, changes to it, import into a site, Tailscale.
Status: works on the VM, including the installation of Tailscale. Left: a real router, and a login to a real tailnet.

**Not now:** firmware upgrades (later through `owut`), WireGuard mesh, RADIUS, captive portal, topology map, OpenWISP import.

## Testing

- Portal: type checks and API tests in CI. No browser test in CI yet.
- Renderer: golden files, settings in and UCI out.
- Transaction: fault injection at every step, in CI against an OpenWrt VM.
- Wi-Fi drivers: real hardware only. A VM will not catch these failures.

## Open questions

- Router models, flash and RAM. Decides the test hardware and whether the size budget is tight enough.
- Number of routers and sites, and whether anyone else will be a tenant.
