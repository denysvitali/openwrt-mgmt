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

The ARM and MIPS binaries of this comparison were not run on a router. The real agent is larger, and runs on ARMv7 and big-endian MIPS.

- The agent is blocking code, `rustls` + `ring`, `tungstenite`. No tokio.
- Skip UPX: squashfs/jffs2 already compress, and UPX costs RAM.
- Budget, enforced in CI: agent at most 3 MB stripped, 8 MB idle RSS.

### MIPS is a hard requirement

Both 32-bit soft-float variants are release-blocking: `mips_24kc` (big-endian, e.g. ath79) and `mipsel_24kc` (little-endian, e.g. ramips/mt7621).
Checked 2026-12-22 under QEMU's 24Kc CPU: Ed25519 signing and a TLS 1.3 connection work on both, at about 1.44 MB per binary.

- It is a tier 3 Rust target: no prebuilt std and no upstream guarantee. mise pins a stable toolchain and the build compiles std itself; upgrade it deliberately.
- All tests run natively, including the VM test on x86-64 OpenWrt. Every architecture is cross-compiled for releases and rolling versions, and
  published if the native tests pass. No CI step runs a MIPS binary. Routers go back if a new agent does not work, and sites with rolling
  updates notice first.
- No 64-bit atomics on 32-bit MIPS: no `AtomicU64` in the agent, and check new dependencies for it.
- Devices with 8 MB flash or 64 MB RAM are out of scope until measured.

A binary is published under each name OpenWrt has for CPUs that can run it, as `apk` wants an exact match. Left out are ARM chips before ARMv7 or without
an FPU (`arm_cortex-a7`, `arm_cortex-a9`), and MIPS before release 2 (`mips_mips32`, `mipsel_mips32`).

## Supported OpenWrt

**25.12, and older ones only to watch.** Vendors such as GL.iNet still ship 23.05. There, the agent comes as an ipk and updates itself with `opkg`,
but always behaves as if `only_monitor` was set: neither the rendered config nor its way back was ever tried on these, and their drivers and
settings differ. The agent decides that itself (`limits.rs`), so no server can change it. One test in the VM runs on 23.05.
Such a router is not a problem: it has a state of its own (`CONFIG_STATE_ONLY_MONITORED`), needs no review, and has no alert about a change that failed, as nobody could apply
another one. The portal says on its page why it is so, going by its version, and wherever the settings of its site are, that it does not get them.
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
    tailscale/      which Tailscale is built for small routers, and what makes it smaller

### The server renders, the agent stays dumb

The server turns org/site/device settings into UCI sections. The agent only knows how to apply sections, report state and roll back.
New portal features then need no agent upgrade, which matters because agents in the field always lag the server.
The protocol is protobuf. The router reports state and the server reacts to it, so a lost message never needs special handling.
Changes are additive. The agent reports its protocol version, and the server must not send fields that version does not know.

### Identity: device keys, not mTLS

1. The agent generates an Ed25519 key on first start. The private key never leaves the router.
2. Enrollment sends the public key with a single-site token. An admin approves the device.
   The token is good for an hour, or has a name and limits (`tokens.rs`): for prepared images, up to a year and so many routers. It lies on many
   routers, so someone will read it, and can only ask to join with it. A router that was removed cannot use the same one again.
3. On each connect the agent signs a server nonce plus the server hostname, so another server cannot pass the answer on.

The server runs behind a reverse proxy that terminates TLS. It runs as one instance, because it keeps the live connections in memory.

mTLS would add a CA, CSRs, renewal and expiry on devices that may be offline for months, and TLS passthrough at every proxy.
Here, revoking a device is one database update. The server is authenticated by normal TLS, with an optional custom CA.
Routers often have no RTC, so the agent keeps retrying until NTP has fixed the clock.
Each router may only use the database for one handshake at a time, and connect 60 times at once, then once a second. The status it sends is limited too
(`pace.rs`). Whoever is faster has to wait and is not turned away, because a router that cannot get through while it tests a config goes back.
The same goes for a slow database: only the router's own answer has 10 seconds. Connections that were given up meanwhile are left out.
If the server has several addresses, one works once the challenge arrived over it. Those that failed are tried last, and all share one deadline.

### Applying config

rpcd's `uci apply` with rollback is not enough. It commits to flash immediately but keeps the snapshot and timer in RAM,
so a power cut before confirmation leaves the bad config in place. The agent runs its own transaction:

1. Refuse if owned sections changed locally since the last apply; report drift instead.
2. Write new and original files to flash, fsync, and mark the transaction live with one rename.
3. Move the new files into `/etc/config`, unless someone edited one since it was read, and reload services. From here on, going forward or back is only renames. JFFS2 refuses even these once it is almost full (up to 0.16 MB of 10 MB left), so a config is only tested if 0.26 MB are left after step 2.
4. Wait for services to settle, or the test would pass on the old config. Open a **new** connection to the server. An existing one can survive a config that blocks new ones.
5. Server confirms the revision: delete the marker. Deadline passes (default 120 s): restore, reload, report failure.
6. Marker found at boot: restore before the network starts.

An edit made on the router during the test stays if the revision does. If it is reverted, `/etc/openwrt-mgmt/edited` keeps a copy of the edited file.

OpenWrt's `reload_config` cannot be relied on after it was interrupted: it announces files that differ from its checksums, and writes those last.
So the agent remembers in `/tmp` which files it changed until the revision is settled. If a reload did not finish, it announces them itself,
the old files too, and retries until that worked, less and less often. The time to confirm starts after the reload.

`dnsmasq` can also miss a change, seen in 25.12.7. OpenWrt runs it in `ujail`, which ignores a request to stop for some milliseconds after a start, and `procd` never sends a second one. From then
on, all changes are ignored until the router restarts, so a new network has no DHCP. It takes two changes in a row, as when the LAN and then the internet come up at boot.
So the agent looks every second whether `dnsmasq` is older than the content of its file (`dnsmasq.rs`). If so for 10 seconds, it stops it, and `procd` starts it again at once. After a
revision this comes before the test of the connection, and also after going back. What was missed before the agent started, or within the same second as a start, it cannot know.
With `only_monitor`, and so on OpenWrt before 25.12, it leaves `dnsmasq` alone.

A failed revision is refused if sent again; retrying takes a new revision. If the agent hangs, a watchdog restarts it, and it reverts on start.

The agent edits UCI files itself instead of calling `uci`. This keeps comments and foreign sections byte for byte, ignores uncommitted `uci` changes,
and lets every step be tested without a router. Syntax it does not understand is refused.

### Ownership

The agent touches only sections it created or that an admin explicitly adopted. Everything else stays under LuCI/SSH control.
Drift is computed on owned sections only. Local edits are shown in the portal, never silently overwritten.
Dropping a created section deletes it; dropping an adopted one leaves it in place.

For a site, the server creates only sections named `mg...`, and sets only the options of radios that it needs. Radios often have others, which
the agent would refuse. Servers up to 0.5 adopted radios as a whole. Such a radio shows no change, and becomes a patch with the next revision.
The router's own networks stay out of its hands: an extra network is a
bridge of its own on a VLAN of the LAN device. A radio that gets turned on would also bring up dormant networks such as the default
open "OpenWrt" one, so those are adopted too, and turned off.

With IPv6 in its networks, a site also sets a suffix on the router's loopback, where it means nothing. OpenWrt gives new networks their part of the
addresses only if an interface that was there before changes too, or when it starts (`share_out_ipv6`).

The one option of a router's own that a site decides about is whether LuCI insists on HTTPS. It does by default, even if the site has no settings,
but as with anything else, only once an admin applies it. What an admin chose for one router counts more. OpenWrt only offers HTTPS with a
certificate, and images from its firmware selector lack the tool that makes one. So the agent makes one when it is told to insist and there is
none, and never replaces one. LuCI stays as it is if it does not run, or if its port for HTTPS is gone from the config or used by another program:
with a certificate, LuCI could take it away from that program at the next boot.

Each extra network says whether it reaches the internet, whether it reaches the LAN and whether the LAN reaches it, in a firewall zone of its
own. Networks do not reach each other. One that the router had already keeps the firewall it has.

With IPv6, a network gets a `/64` of what the provider gives the router. There is no DHCPv6: devices choose their addresses, and the firewall
only lets them look for the router. There is no NAT, so nothing but the zone keeps guests out of the LAN, which the VM test tries. OpenWrt gives the
largest networks their part first and then goes by name, so the LAN is not affected unless it is as small and comes after `mg`. The review warns then.

A network can have a DNS service that filters, from a list in the portal or an own one such as a Pi-hole. There are no lists on the router, as they
need memory. Only its addresses are stored, so the server knows no services. Devices get them by DHCP and, with IPv6, from the router's
announcements. So such a network needs one for each, or devices would ask the router over IPv6 and get around it. For devices that bring their own,
the firewall sends all DNS there and blocks the encrypted kind on port 853. DNS over HTTPS looks like any website, and gets through.

Real routers do not look like the default config. The LAN may have another name, or be one of several VLANs on one bridge. So an admin says which
of a router's networks is the LAN of the site, and which it has already of the others. The server never guesses: until that is clear,
nothing can be applied, because Wi-Fi in a network that does not exist is on the air and leads nowhere. It looks at the config and not
at the state, as what a router gets must not depend on a cable. Firewall zones are found by the networks in them: `lan` and `wan` are often
left over from the defaults, without any.

### Pausing and blocking a device

A site has two lists of MAC addresses, and a device is on one at most. **Paused** devices stay connected but do not reach the internet: one firewall
rule on the gateway, so it works for cables too, but not where an unmanaged router is the gateway, which the portal says. The firewall lets
connections go on that are open already. **Blocked** ones cannot join the Wi-Fi.

That is `macfilter` on each network. It goes through review and rollout like any config, and
the others do not wait for those that were blocked. hostapd starts a network again when its list changes, so whoever is on it is gone for a second.
Phones make up addresses, so the portal says that this is no protection. Agents that would refuse the option do not get it, and the review says so.
Disconnecting is one fixed message for one address, without a ban, and only takes effect if the device is there.

A pause can be for certain times of some days, which are rules of the router's firewall, so they work without the server too. One that goes over midnight
takes two rules, as the firewall looks at the day it is. An agent that does not know times gets no config with them, or the pause would be for good.

- **Summer time:** the kernel compares with UTC, and which time that is gets decided when the rules are loaded. So the agent looks at the offset of the clock every
  minute, tells it to the kernel as OpenWrt does at boot, and has the firewall loaded again if it is another one (`clock.rs`). It does so without the server, and
  only if the router has such rules.
- **The time zone** is that of the router, which is UTC until someone chooses another one. The review warns then, as the site does not touch it.
- What is open already goes on, as with any pause: a video can last beyond bedtime.

### Several passwords on one Wi-Fi

A Wi-Fi can have more passwords next to its own one, each with a name and, if wanted, for a single MAC address. So access can be taken from one person
without a new password for all. Each is a `wifi-station` section that lists the Wi-Fi it is for: without that, OpenWrt would accept it on all, also on the router's own.

- **Only with WPA2.** With WPA3, the router has to know which password a device will use before the device has said anything. A password for one MAC address would
  work, but OpenWrt 25.12 does not load a changed list of them until the Wi-Fi starts again.
- hostapd loads the list while the Wi-Fi stays on, and disconnects whoever used a password that is gone. It computes a key from each, so there are at most 32.
- An agent that does not know them gets no config with them, as leaving them out would lock people out.
- Whoever loses their password counts as someone who did not return, if they were on the first router of a rollout.

**A network for a password:** each can lead to another network of the site, also to the LAN from a Wi-Fi that is not in it. Read in the sources of 25.12.0 to 25.12.7 and tried in the VM:

- The default `wpad` can do it. A `wifi-vlan` for each other network gives the Wi-Fi one more interface, such as `phy0-ap0-mg1`, which `netifd` puts in the bridge of
  that network. The number that connects it with the passwords is never sent. It starts at 4001, so that a `wifi-vlan` that someone made for all Wi-Fi does not have the same.
  With the full `wpad`, hostapd would put them into a bridge of its own, `brvlan4001`, without any addresses. If it does so after `netifd`, devices get nowhere. `dynamic_vlan` keeps it from that, and changes nothing with the default one.
- Everything without a number, such as the main password, stays in the network of the Wi-Fi. If the interface is missing, hostapd turns the device away.
- **Changes start this Wi-Fi again**, for a few seconds. If only the list changed, hostapd would leave a device where it is as long as its password is good for anything, and
  `netifd` would leave the interface in its old bridge. So a digest of the list is in `nasid`, which means nothing without fast roaming, and makes hostapd start over. It is
  hidden like a password, as it would allow to guess them. Without a password for another network, all is as before.
- **Not with fast roaming:** before 25.12.7, whoever moves to another router ends up in the network of the Wi-Fi. This can change once no router has that anymore.
- **Not with separated devices:** Linux only separates those on the main interface.
- **Not on each radio:** some drivers have no such interfaces, such as `ath11k` in Linux and `ath10k` with some firmware, and hostapd would leave the whole Wi-Fi off. The agent reports which can,
  and a router with another one gets no config until the Wi-Fi is left out there.
- An agent that does not know this gets no config with it, as its devices would end up in the wrong network. This also counts for rolling versions with protocol versions 10 and 11.
- A network cannot be removed while a password leads to it. In a blueprint, a site that left out the network does not get the Wi-Fi either.
- Real radios have not run this yet. Simulated ones cannot show whether a driver encrypts and forwards for these interfaces as it should, also with hardware offloading.

### Changing a router's own config

Everything else a router has is changed by an admin, one router at a time. `DeviceSettings.edits` names a section and only the options
to change, so what someone sets up in LuCI next to them stays. They become `patch` and `remove` sections in a revision, with the same
review, test and rollback as anything else.

- Most firewall sections have no name. The router finds them by a hash of their content and gives them one (`mgx...`). If the content
  changed since, the edit is refused and the admin has to look again.
- An edit that is dropped leaves the value on the router, because someone may count on it by now. Going back does not.
- Reports contain the config, but options outside the policy, and passwords, only by name. The hash the portal gets leaves them out too, so
  that nobody can use it to guess a password.
- The server also gets a hash of each whole section, to say which content a change was made for. It is an HMAC with a key that never leaves the router
  (`fingerprint.rs`), as a compromised server could try passwords on a plain one. Agents up to 0.6.0.32 sent that. So that what was queued before still works,
  a router takes plain ones too, but only 64 in each of the next 16 revisions after it got its key, which limits how often anyone can guess. The name of
  the section is part of the HMAC, or the server could create sections with passwords to try, and see which one gets the same.
- The server only passes these hashes back. With another key, such as a new one for one that is damaged, a change that waits is refused once, as if the section was
  edited, and nothing else happens. The first report replaces all that the server had, except in the last 50 revisions, which are encrypted, and in backups.

### Open to the internet

The portal says what the firewall of each router lets in, with the same rules as the warnings of the review (`exposure.rs`). It reads the reported
config like OpenWrt's `fw4` does, also where a missing option means "all", and looks at one rule at a time. It says that it cannot tell if
an option that matters came without a value. Port forwards are listed, but only what hardly anyone wants is orange: SSH, DNS or the web interface
of the router, or all devices of a network. It only looks at the zone called `wan`, or else the one that leads to the internet, so not at
a second line in a zone of its own. If the router in front of this one gives it a private address, the portal names that network
instead of the internet, as what is behind the other router cannot be seen from here. It does not see scripts, UPnP, or what a router in front of this one does. So "nothing found" is
never shown as "safe". Access points without a way out of their own are left out.

### A port for a network

An admin can give a port of a router to a network that the site creates, such as one for a camera. The port leaves the bridge of the LAN and joins that
of the network, without a tag. This changes one option of the router's own bridge, so it belongs to the settings of that router (`ports.rs`).

- The server stops setting an option that nobody asks for, and it stays as it is. So a port that is back in the LAN is remembered, or it would be in none.
- Not the port that leads to the internet, as far as the router knows it, and not the last one of the LAN. If the bridge has a list of VLANs, that
  says what is on which port, and the server leaves it alone.
- Once its network is gone from the site, nothing can be applied until an admin chooses another one. It never returns to the LAN by itself, as
  what is plugged in may not belong there.
- The review warns if another router of the site is behind the port. That one would still reach the server, so nothing would go back.

### Going back

A rollback by itself only helps if the router loses the server. A new Wi-Fi password can lock out everyone at the site while the router is fine.
So the server remembers who was on the Wi-Fi before a change and says if they do not return, and an admin can go back.
This is in the database, for a day. Devices on a cable are only shown, because many of them sleep.

A revision only has what the server wanted, and that is not enough to undo it: the router's own Wi-Fi would stay off. So each revision keeps
what it took from the router's own config, whole sections or single options. Going back sends the older revision together with what later
ones took. That way, even the state before the first revision can return, as long as all are there: 50 are kept. What the router never reported,
such as passwords, stays as it is, and the review says so. Settings do not change, so applying them brings the change again.

### Importing

A new router often has a config that should become the site's. Importing moves its Wi-Fi and fixed addresses to the site, and adds edits that
turn off the router's own ones. Both arrive in one revision, so the Wi-Fi is never there twice or not at all. Networks stay on the router, and
the site only learns about them, so that access points can offer them. What the site has already wins, but a Wi-Fi with another password is not
imported, or its devices could not join anymore. Nor is one with a MAC filter or passwords per device, as a site cannot have these. Other options
that get lost are listed. The router sends its Wi-Fi passwords only when asked during an import, never in reports.

### Channels

Which channels a radio may use depends on its hardware and the country, so each router reports them, and which of them need a check for radar. The
portal only offers those, saving another one is refused, and the review warns, also if only a part of a wide channel is not allowed: hostapd would
leave the Wi-Fi off without a word. What a router reports is about the country it has now. If its site has another one, nobody knows until that is
applied, so the portal offers all and says so.

Some radios, such as many with `ath10k`, have a country of their own that no setting changes, so nobody ever knows. The plan for a site then only proposes channels
that are fine almost anywhere: 1 to 11, and 36 to 64 (`channels::usual`).

On 2.4 GHz, a channel reaches into the four next to it. Two routers of a site that are so close disturb each other, while on the same channel they take turns. So
the portal warns about the first, and not about the second (`channels::overlaps`).

If Wi-Fi of the site is still not on the air after 12 minutes, the portal says so, and there is an alert (`silent.rs`). That is enough to listen for
radar. The time starts with each connection, as a router connects anew with each config and after each start. Nothing goes back because of this: the router
is fine, and someone may still be on another band.

**A plan for a site** (`channel_plan.rs`): its routers look for other networks, never two at once, so that people can move to another one. What they
find is only in memory, for a day. Then the server proposes channels, and an admin chooses for which radios to save them. The rest is as with any setting.

- What counts is how strong the other networks are, not how busy, as few of them say so. Networks of the site count like those of neighbors, but may move too.
- A radio only moves if that is clearly better, as it interrupts everyone. To a channel with radar, only if more than one strong network is in the way.
- Widths stay. On 2.4 GHz, only 1, 6 and 11 are proposed. A radio in between, such as on 7, moves first and without a
  clear gain, as it is in the way of both sides. 120 to 128 never are, because the check for radar takes ten minutes there in Europe.
- Radios that connect routers with each other stay, as they may not find each other again. So does one that could not listen.

### Replacing and moving a router

A new router is approved first, as its report says what fits (`place.rs`). Then it gets the settings of the old one, and the router itself changes
with the usual review. Radios are matched by band. A change to the old router's own config comes along if the new one has the same section, and
if the network devices in it exist. The rest is listed, as is what was set up on the old router itself, because that cannot be copied from a report without passwords.

The old one has to be offline, or two routers could have the same addresses. It goes to the archive: `archived_at` is set and `approved` is not,
so that nothing counts on it anymore, also on an older server. It keeps its events, outages and measurements, and cannot connect: with its old config,
it would do the same job as the new one. Moving to another site drops what refers to networks and Wi-Fi of the old site by number.
Neither works while a change is on its way to the router, or may still go back on it. Whether the broken one still had to go back does not matter.

### Settings that sites share

A blueprint has Wi-Fi, networks and a country for several sites. Fixed addresses and HTTPS belong to each site. What a site gets from it becomes
part of the site's own settings, right when the blueprint is saved and in the same transaction. So the renderer, an import, or an older server do not
have to know about blueprints, and joining, leaving or removing one changes no router.

- **Ids:** each item gets one of the site, for good, as it ends up in the names of sections. `BlueprintLinks` says which stands for which.
- **Changes follow field by field.** What is the same in both follows the blueprint, and what a site has changed does not. So a site with other bands
  still gets the new password. The portal says what is different where, and can take over what the blueprint has.
- **Left out** is a link to an item that the site does not have. What the blueprint removes goes everywhere, unless something else in the site needs it.
- **Joining** links what has the same name and leaves it as it is, because devices there know that password.
- **Addresses** of networks always belong to the site. A new one gets the first that is free in the org, counting from the one in the blueprint.
- If the change does not fit one site, such as a VLAN that is in use there, nothing is saved, and the error names the site.
- Whoever edits one of the sites meanwhile is told to start again. Changes of shared settings in one org wait for each other.

The review covers all routers of these sites, and applying is one rollout: one router first, wherever it is, and then the others.
Copying the settings of another site is the same as joining and leaving at once.

### Tailscale

Part of a revision, but set up after the revision is confirmed, because installing it takes longer than a rollback may wait. It has a
guard of its own: after each change, a new connection to the server has to work, or it is turned off. The same happens at boot after a
power cut in the middle. If the server is gone for 10 minutes, the router tries once without Tailscale and then with it, and turns it off if
only the first works. It never takes DNS or an exit node from the tailnet, and never offers a shell.

OpenWrt's package takes 30 MB of flash, which small routers do not have. They get a build of the same program that has only the features used
here, no line numbers for stack traces, and is only optimized for speed where the traffic goes through. It is an image of 4 MB that is mounted
as it is, so only what is in use gets unpacked, and the kernel can drop that again. UPX would need 18 MB that it cannot drop. If memory runs out,
Tailscale is what the kernel ends first. It takes about 15 MB and has to find 27 MB before the first start, so 128 MB of RAM are usually enough, and
64 MB are not.

The image is on flash if that leaves the 1.7 MB that an agent update needs for a while. Then 16 MB of flash are usually enough. Otherwise, it is in
memory, and the router downloads it again after each restart. It does so without help from the server, which may only be reachable through Tailscale.
A new image is always complete in memory before it takes the place of the one before, as flash has no room for both.

The images are published with each version of the agent, and checked like the agent itself. The checksum is in the name of the file, and the router
compares it at each start, as flash wears out. The same sources give the same image, so Tailscale only restarts after an agent update that brings
another one.

**Sites reach each other** if the gateway of each offers its LAN and uses what others offer (`connections.rs`). There is a switch for each site, which only
fills in the settings of its router, so nothing about it is stored elsewhere, and review, trial and going back are as always.

- **Overlaps are refused** before anything changes. The routes of Tailscale go before a router's own, so devices in a network that is also somewhere else would
  lose their router. That goes for all networks a router knows a way to, such as the one between it and the router of the provider, and for what other
  machines in the tailnet offer. A network that a site gives up counts until its router stopped offering it. One that comes later is shown, and is a warning in each review of these routers.
- **Only networks in the zone of the LAN** can be offered, as the firewall keeps the tailnet out of the others. Sites see the address of the router and not
  that of the device, so nobody needs a way back.
- **What is left to do** comes from the routers: which networks the tailnet lets through, their own and those of others. That needs protocol version 10. We have
  no key for the tailnet, so approving a network happens in its admin console.
- Disconnecting leaves the router in the tailnet, as an admin may count on reaching it there.

### Software that config needs

Some config needs packages that OpenWrt does not bring along. The agent has a fixed list of them (`policy::Feature`), and installs one from OpenWrt's own
repositories once a config needs it. The server cannot ask for it in any other way, and never names a package.

- **Before the trial:** the agent holds the config back while it installs, and then the server sends it again. So the trial has a short deadline as
  always, and shows whether the router still reaches the server with everything in use. If it cannot be installed, the revision fails and nothing has changed.
- **Space:** what it takes has to be free, and on top of that what an agent update needs. The agent installs nothing while Tailscale, the agent or
  OpenWrt is changed, and the other way around. The server does not always know that, such as while a new system moves to a disk. So a config that has
  to wait is asked for again once that is over, and once a minute until then, as an admin may have sent another one.
- **It stays** when no config needs it anymore. It does nothing then, `apk` could take along what someone else uses, and going back needs it again.
- **Upgrades of OpenWrt:** an image from the portal has it, as it has all packages. After any other upgrade, the agent installs it again once the server
  can be reached, and tries every ten minutes.

- **A restart**, once, if OpenWrt has to start again to know what is new, as it does for WireGuard. The network alone could be started again too, but a router
  with the config it had is what comes back after every power cut. If it still does not know it then, the revision fails. It waits if the router has only
  just started.

### Traffic shaping

SQM with cake, which is two numbers for an admin: a bit less than what the line can do in each direction. It is a `queue` in `/etc/config/sqm`, changed like
the rest of a router's own config, so review, trial and going back are the same. The scripts of SQM put its options on command lines and run what `script`
names. So the agent checks the values too, and only takes `piece_of_cake.qos`, as well as at least 500 kbit/s in each direction: with less, hardly
anything gets through, and the router could still reach the server. `overhead` is always 44, which is a bit too much for most lines and enough for all but old ATM.

Connections that are offloaded pass by it. So the portal turns flow offloading off in the same change, and the review warns if it is on. It stays off
without shaping, like any change that is dropped. Small routers cannot shape fast lines, which the review says too.

### WireGuard

For those without Tailscale: single tunnels with phones, computers and other routers, on the gateway of a site. It needs a public address.

- **Keys:** the router makes its own in `/etc/openwrt-mgmt/wireguard.key`, adds it to the config on its way to `/etc/config`, and only tells the public
  half. It stays when the tunnel goes, so going back does not lock out anyone. The browser makes that of a phone and shows it once, as a QR code. So the
  server knows no private key, and a config that was lost means adding the phone again.
- **What goes through it:** only private networks (`policy::is_private_network`), which the agent checks too. So no tunnel can take the default route or the
  address of a server on the internet. That includes the port, as OpenWrt's script makes new lines of each `\n` in it. If the server is in a private network,
  the trial finds out. The server refuses networks that overlap with others.
- **Order:** set up and apply first, then add phones, as their config has the public key of the router.
- Whoever is in the tunnel reaches the router itself, and the LAN and the internet if an admin wants that, but not each other.
- `qr.ts` draws the code, so there is no library for it. Its test has codes that a scanner has read.

### Switches

Small switches from MikroTik run SwOS, which cannot connect to a server, run scripts or do HTTPS. All it has is a web page that gets its data from a few files, such
as `link.b`. So a router next to them reads these for the server, every minute (`switches.rs` in the agent). Seen on a CSS326 with SwOS 2.20. SNMP would be official, but knows no VLANs.

- **It only reads.** SwOS puts each change in place at once and never goes back by itself, so a wrong VLAN would need someone at the switch.
- The agent sends the files as they are, and the server knows what they mean (`swos.rs`). They are not documented, so a new SwOS may need a change, but no new agent.
  Of the counters, it only sends those that are used, as the rest would be most of it.
- The list of files is part of the agent, which only asks private addresses in networks that the router is in. So a compromised server cannot use this to look around elsewhere.
- **The password** is that of the only user there is. The server encrypts it, and the router has it in memory for as long as it is connected. It also has to be entered
  again when the address changes, or an editor could have it sent to a device of their own. Anyone who sees the traffic can try passwords on what SwOS takes as proof.
- **Charts** show traffic and broken packets of each port, and the temperature, for 30 days. `switch_sample` has one row per switch and minute, apart from those of
  routers, as these come at another time and have a limit of their own.
- What else a switch does right now is in memory, as with routers. The database has its last 50 configs, as files. They are compared after putting both into words, so
  that another version of the server does not look like a change.
- A switch is known by its MAC address. If another one answers at its address, nothing is mixed up, and the portal says so.
- The portal warns if a port puts devices into a VLAN without being a member, and if the two ends of a cable between two switches have different VLANs. Which port leads
  to which switch comes from where they hear each other's MAC address. Often only one end hears the other, as a switch says little. Then the other end is the port with
  most of what the first one hears elsewhere (`ends` in `switches.rs`). Without a clear answer, there is none.
- The map of a site has them between its routers, and devices on a cable say which port they are plugged into, unless another router or an unknown switch may be in
  between (`Cabling` in `wiring.rs`).
- The router gets the list only after its first report. Before that, it may be testing a config, and then it listens for nothing else.
- Neighbors with an address by MikroTik are offered. Whether they have SwOS shows once they are added.
- A router that takes the place of another one gets its switches.

**RouterOS** was looked at too, but not built. There are no packages by others, so it would take a script on the router. What was tried on 7.25.3 in a VM: its safe mode
undoes changes if a script ends, but not after a power cut, and not with more than 100 changes.

### Rolling out

Saving settings changes no router. An admin reviews what would change on each one, in plain words and with a warning if devices may not be able to
join anymore, or if the firewall lets more in, because a router that still reaches the server does not go back by itself. Then the admin applies
it. The config itself is one click away. The request carries a digest of what was shown.
That creates one revision per router. The first one goes alone, preferably one that is online and has Wi-Fi clients. The others are
cancelled if it fails. The server confirms a revision only if it has sent it and not replaced it since.

The others follow once the first router confirmed it **and its clients are back** (`rollout.rs`): at least one, and at least half of those that
were on its Wi-Fi. Those that moved to another router do not count, because that one still has the old config. After 5 minutes, the rollout is
shown as paused, with an alert. It still goes on by itself if they come back within a day, or if an admin presses "Continue" or "Go back". With
no clients before the change, such as at night in an office, there is nothing to wait for. A first router that has just connected only gets the change after its first report, which says who is there. Being on the Wi-Fi does not prove that the network behind it works.
If the first router gets another change meanwhile, the others are cancelled, as what they waited for is gone.

**Going back by itself** is only for those who ask for it when applying, because phones leave at night and get new addresses. It does not look at
clients: someone has to press "Keep" within 15 minutes, an hour or a day, or all routers with the change go back and the others do not get it.

- The time starts when the first router has the change, and again when the others get it. After a restart of the server, at least 5 minutes are left.
- Until that is decided, another change for these routers is refused, or it would not be clear what to go back to.
- Going back is a normal revision for each router, made once it is online and has reported what it has. Each is tried only once. If it is not
  possible, or was edited on the router since, that is shown, with an alert. The review says before what cannot come back, such as passwords.
- What was decided stays decided: pressing twice does nothing, and after "Keep", the history is the way back.

**Later:** a change can start at a time, or in the window of each site (`window.rs`). It is made when it is applied, so what was reviewed is what
the routers get. Until then it is `planned` and another change replaces it.

- A window has days, a time and a time zone. Postgres knows when that is. It is as long as ever when the clocks change: a time that is skipped in spring
  comes an hour later, and one that comes twice in autumn counts once.
- Whoever does not get a change while the window is open waits for the next time. What has started still ends, and going back never waits.
- "Continue" and "Start now" do not wait for a window, as someone is there. "Keep" does.
- If a planned change goes back by itself, there is an alert to decide about it, as whoever planned it may be asleep.
- An older server does not know `planned`, so after going back to one, these changes wait for an admin instead of starting at noon.

A router may have another revision than the database knows, such as after restoring a backup. Then there is always something to apply, with a
warning, and queued revisions with a number that the router has seen are dropped: it would refuse them, and has something else under that number.

**After restoring a backup** (`backup.rs`), what was open back then must not go on: a planned change may have been cancelled since, and one on trial kept, but its
time is long over. So the server compares at each start where its database is with the last time: the system, the timeline and the table `server_run`. That is in a comment
on this table, which `pg_dump` and copies of the whole server both keep. If it is another place, all that is planned, queued, sent or on trial ends, and no router
gets or loses anything until an admin applies something.

- Nothing can be applied to a router until it has connected again, because its revision, and the numbers it has used, are not known before.
- **It is said:** each org with such a change gets an event, and an alert for each router until it gets another change. The changes themselves say why they ended.
- Everyone has to log in again, or sessions that someone had ended would work again. API keys stay, as programs depend on them.
- A major upgrade of Postgres and a failover look the same as a restore, as the last changes may be missing there too. A copy of the disk does not look like one. Then at
  least, a router with another revision than the one to undo does not go back.
- Nothing in the database can prove that nothing was lost: a restore to a point in time also has the same system and a new timeline. So there is no exception for a failover.
- It only looks when it starts. After a failover that it lived through, the next start ends what is open then, maybe days later, and a change on trial stays.
- Backups from before this was there have no such comment, so they are not noticed.
- Nobody can tell which access was taken away after the backup, so memberships, invitations and keys are back. The README says what to look at.
- A wrong `ENCRYPTION_KEY` does not stop the server, or all routers would be offline. It says so in the log and the portal, and refuses to save over what it cannot open.

### Agent updates

The server asks for a version, by number only. The agent downloads it from GitHub, or from a mirror set on the
router, checks it against the published checksums and refuses anything older. So a compromised server cannot supply code, and
whoever can publish releases of this repository can. The work is done by a copy of the old agent as a service of its own:

1. Keep the current version in `/usr/lib/openwrt-mgmt-old`, as links to its files and to the database of `apk`. `apk` puts new files in the place of old
   ones, so these take no space until then. With `opkg`, it is the old package instead.
2. Install the new one. Its package restarts the agent, which would revert a config that is being tested. So this waits for such a test, 10 minutes at
   most, and from then on the agent takes no config until the update is over. It then sends its status, and the server sends the config again.
3. If it has not sent a report after 3 minutes, put the old files back (`go-back.sh`). After a power cut, the boot script does. Connecting is not enough:
   collecting a report is where a new version may trip over what it finds on a router.

This needs 1.5 MB of flash for a moment, measured on JFFS2 with a package of 1.11 MB: 1.25 MB for the program and the database, what JFFS2
keeps for itself, and some to spare. With less, the agent says what is missing before it downloads anything. Without the old program on flash, 0.3 MB would do, but a power cut would
leave no agent, so that is only for an admin (README). Agents before 0.7.0 kept the old package next to both programs and need 2.5 MB. The server does not
tell them to update with less, as they would download it each time. After failures, it waits longer each time, up to a day.

The restart would undo a config that is being tested. So the server keeps a new one until the update is done or has failed, but for half an hour at
most.

The list of checksums can be signed with Ed25519 (`mise-tasks/sign`), which covers the agent, its fallback and Tailscale, as all go through `Source::find`.
The version is part of what is signed, so an old list cannot pass for a new one. The agent insists on that once it has keys in `release-keys.txt`. There
are none yet, and the workflows refuse to publish something that routers with keys would not take. The README says how to turn it on.

Unless an admin asks for it, updates only start while the window of the site is open, if it has one, and one router goes first. The others follow once any router has sent a report with the new version, and stay if one had to go back.
They also stay while a router that was told to update has not been seen since, no matter which version is next, as an outage and a dead router look
the same. An admin can still update them one by one, or remove the router that is gone.

Normally, that is the release the server was built as. Sites can opt in to **rolling updates** and get the agent of every commit on `main` that
passes CI. Such a version is the release plus the number of commits that changed the agent since, like `0.3.0.7`, so it is between two
releases and the next one replaces it. The packages are in one GitHub prerelease that keeps the newest ones. Only the server image of
`main` knows its rolling version. Agents before 0.3.0 do not understand such numbers and get the release first.

### Upgrades of OpenWrt

An upgrade only keeps settings, no packages. So the agent adds itself to what `sysupgrade` takes along, however that was started: the files of its
package in one archive, a script for the first boot, and the links that start its services. The archive is in memory on both sides, and the flash
only has to hold what is kept twice for a moment. If that could be too much, the agent stays behind, because OpenWrt would lose the settings too.

- The script needs no internet and no `apk`: the binary is static, so it runs on any release. If the archive is damaged, nothing of it is unpacked,
  and the router starts without the agent.
- It runs before all others, as a config that was being tested has to go back before OpenWrt adapts the files to the new release, and before the network starts.
- An image that has the agent already keeps its own.
- `apk` only knows the agent again after its next update, whose package also replaces the scripts it finds.
- Tailscale is not kept. The agent installs it again once the server can be reached.

This does not make a bad image harmless: most routers have one firmware slot, so there is no way back.

**From the portal**, an admin starts each upgrade by hand, within a release line, and for one router of an org at a time. OpenWrt's build service
(`sysupgrade.openwrt.org`) makes an image with the packages the router has, as a standard one lacks what someone added, such as the modem
driver it is online with. `owut` does the same, but not every router has it, and it neither knows about the agent nor what we would have to show.
So the agent asks the service itself (`firmware.rs`), and the server never sees an image: it only passes on the version and checksum that the
router has reported and an admin has seen.

- Looking for a version changes nothing on the router. The build service learns its address, model, version and packages, which the portal says.
- If there is no image, the portal says why in the words of the build service. The agent asks it without `wget`, which drops the text of errors.
- Packages that OpenWrt does not know are named, and so are those that images for the model usually have but this router does not.
- The router refuses while a config is tested, or Tailscale or the agent is changed, and if its packages changed since. The image has to fit into the
  memory with room to spare, have its checksum, and pass `sysupgrade -T`, which knows whether it is for this board.
- Then `sysupgrade` starts, and ends before it has written anything if the agent would have to stay behind (`OPENWRT_MGMT_REQUIRED`).
- With programs on a disk (extroot), the disk would put those of the old system over the new one, and OpenWrt does not notice. So the image only has what brings
  the router online, and the new system starts from flash, with the disk turned off. Once it has reached the server, the agent sets aside what is on the disk,
  copies the system there, turns it on and restarts, then installs the other packages again (`extroot.rs`). Until the disk is turned on, the router
  can do without it. A server that is only reached through Tailscale is refused, as that does not fit on flash.
- What the config needs may have stayed on the disk, such as an ad blocker that answers all DNS questions, or what starts a modem. Three things help:
  - Next to drivers and what `netifd` uses, the image gets more that a router may be online with (`WAYS_OUT` in `firmware.rs`).
  - Until all is back, the router itself asks the DNS servers of its internet provider if it cannot find the server or OpenWrt's packages (`dns.rs`).
    This is in memory. Its clients have no DNS until the packages are back.
  - Without the server for 10 minutes, the agent turns the disk on again as it was, once, and restarts. The old programs then run on the new system.
    OpenWrt allows that, and it works within a release line, as the image has all `kmod-*`. The portal says so. Not once the disk was touched.
- The settings have to fit on flash, or the router loses them and the agent. The agent looks at the flash itself (`room_on_flash`), as `df` only sees the disk,
  and refuses if it is not sure. `sysupgrade` counts again with the real sizes, and also refuses.
- Turned off for these since 2026-12-24, when the first real one did not come back. The server refuses, as agents
  in the field cannot be changed: if the router said that it has a disk, but also if it has `block-mount`, without which
  OpenWrt cannot start from one, or does not say what it has (`firmware::problem`). The cause is not proven until someone has seen that router.
- Until the router is back, for half an hour at most, it gets no config, no other agent and no restart. If it is not seen for 15 minutes, the portal
  says so and there is an alert.

### Data model

`org -> site -> device`. Networks, SSIDs and DHCP reservations belong to a site, with per-device overrides, such as Wi-Fi
that a router leaves out. New Wi-Fi goes everywhere.
Every table carries `org_id`. A request is about one org, and handlers only get ids as `SiteId` and `DeviceId`, which check that
the thing belongs to it. Queries for lists filter by org themselves. Updates of one org do not wait for or fail with another's.

- `site.settings` and `device.sealed_settings` are protobuf messages (`settings.proto`), encrypted and always edited as a whole. They are stored, so changes are additive only. `device.settings` is what older versions saved.
- `blueprint`: the settings that sites share, stored in the same way. `site.blueprint_links` says what they became there.
- `revision`: immutable rendered config per device, with its state and what it replaced.
- `rollout`: what is still open about revisions that were created together. Without a row, nothing is.
- `device`: applied and failed revision, last seen, model, OpenWrt version, and its radios and LAN as last reported.
- Clients and leases are kept in memory for connected routers only, and put together when someone looks: the gateway knows names and addresses, an access point who is on its Wi-Fi.
- Which router is behind which port comes from the same reports (`wiring.rs`): a router is behind all that hear it on a port that does not lead to the
  internet, and connected to the closest of them. If their bridges contradict each other, it is behind none. It is a tree in words, not a map to arrange.
- `outage`: when a router was away for more than three minutes, for a year. `ended_at IS NULL` while it is. `server_run` says when the server was there to notice.
- `webhook`, `alert`: where an org gets its messages, and which problems there are to tell.
- `event`: what happened and who did it, for a year. Outlives the router or site it is about.
- `sample`: one row per router and minute with all its measurements, kept for 30 days, about 20 MB per router. `series` says what they are.
- `daily`: bytes over the line and time away, per router and day, for a bit more than a year.
- `client_sample`: the same for its Wi-Fi clients, about 95 MB for 30 of them. Apart, so that the charts of a router need not read through them.

### Restarting a router

One fixed message. The server refuses it while a config is tested or the agent is updated, and the agent itself while it or Tailscale is changed. A
router also does it only after five minutes, so that a server that keeps asking cannot take it out of service for good.

### The system log

Shown when an editor asks, with a fixed command, and stored nowhere but on the router, as it can tell what people do. After a revert, the router keeps
what the log said right before it, because that is why it went back. It looks only once the old config is back, so this never delays it. Like the
log itself, this is in memory, so after a power cut there is nothing to see.

### Measurements

The agent sends OpenTelemetry metrics (OTLP) over its connection, so they need no second login or port. The server uses its own
clock, as routers may start in the past. Counters are stored as they are and turned into rates when read. Charts show averages,
and the highest value of some as a band, as a minute without internet would not be seen in a month otherwise. Prometheus gets the
current values, and the Helm chart has rules for alerts. An access point has
no internet traffic of its own, so it shows what goes over its Wi-Fi, and only gateways count towards a total.

- **Radios:** noise, signal of the clients, packets sent again and lost, and what the channel is used for. Interference is the time it is busy
  without the router or its clients. Not every driver can tell, so parts may be missing.
- **Networks nearby:** only when an editor asks, and not stored. One router of a site at a time. A scan takes one radio after the other off its
  channel again and again, for up to 40 seconds. It runs beside everything else on the router, so a change never waits for it.
- **Clients:** signal, speed, loss and traffic of up to 64 per router, found by their address across all routers of a site. This also shows who was
  there and when, for 30 days, and who used the most in the last day. Traffic is that over Wi-Fi, no matter where it goes, as counting what
  passes the firewall would get in the way of offloading.
- **The way out:** 30 pings a minute to the gateway, the DNS server and our server. Routers talk to these anyway, so nobody else learns about
  them. Who never answers is left out. Results only arrive while the router is connected, so an outage is a gap and not a loss of 100%.

- **What runs full:** connections, storage and memory. A full table of connections looks like a dead line, as only new ones fail.
- **Cables:** the speed of each port. There is only an alert for the port towards the internet (`cables.rs`), if it was faster within a week, because
  devices on the others slow down while they sleep.

**Totals for a year** (`daily.rs`): each new sample adds what went over the line since the last one that is stored, to the day it arrives. So nothing is lost or
counted twice when the server or the line was away, only when a router restarts, what came after its last sample. An access point has no line of its own. The time
away is summed up every hour. Days are in UTC for all sites, so months can differ by an hour or two from those of a provider.

### Outages

A router says since when it is running once it is back. If it started in the meantime, it had no power. Otherwise its line did not work, or, if the server
was not running for most of that time, nobody can tell, and it does not count against the router's availability. After a start of the server, an outage
only opens after five minutes, as all routers have to come back first.

### Notifications

Orgs on a shared server have no Prometheus, so the server sends messages itself, about the same things as the alerts of the Helm chart. Each
org has one webhook. `alerts.rs` compares every minute what is wrong with what is in `alert`, which also says who knows of it. So a restart
neither repeats nor loses a message, except that one is sent twice if the server stops in the second between sending it and noting that.

- A problem has to last for a while. Its message waits two more minutes for other routers of the site with the same one, as they rarely fail in the same second.
- What does not get through is tried again after a minute, and then up to an hour. If the problem is over by then, there is only the message that says so.
- What was wrong before the webhook was set up is never mentioned, not even when it ends. A new address for it changes nothing about that.
- What the server cannot tell, such as the temperature of a router that is offline, neither starts nor ends anything.

Tenants could use the webhook to reach what only the server can (`webhook.rs`). So it takes `https://` only, looks up the name once, refuses it if
any of its addresses is not a public one, connects to exactly those it checked, and follows neither redirects nor proxy settings. It does not read what comes back, and
the portal only says that it did not work, in the same words for a private name as for one that does not exist. An org gets at most
60 messages an hour, and one with a slow server only holds up itself. The address is often a secret, so it is encrypted and never shown again.
Names from routers lose all characters that a hostname cannot have, and what is left is escaped for Slack and Discord.

### Events

Every change through the portal or the API leaves an event, written by `events::record` in the same transaction, so this is the audit log too. What
routers do by themselves is there as well: a config that works or failed, another agent version, a restart, a new address. Events name what
changed, never the values of settings. Each router only gets a few of a kind per day, and what routers do cannot push out what people
did. Only admins see events about who has access. Removing an organization removes its events.

### Portal

A React app in TypeScript, built with Vite and included in the server binary, so there is still one thing to deploy.
Its API is protobuf over plain HTTP: one schema gives both sides their types. The page polls every few seconds.
For that, a site is only planned again once something it depends on is different in the database (`glance.rs`). Reviews and applying always plan anew.
Mantine draws it, with charts of our own and no other library for routes or state. It is dense and calm like UniFi: a narrow rail of icons, tables, a panel at the side to edit, a bar for what is waiting to be applied, gray with one blue. On phones, the navigation is at the bottom, rows show their facts in a line below the name, and dialogs fill the screen. Routers and sites have tabs, which are in the URL. People log in with Google or another provider, or with one password if none is set up.

The view is in the hash of the URL, also through a login with a provider, and only what `view.ts` can parse is ever opened. Links from alerts name the
org, as people can belong to several. What is not in the org looks the same whether it exists elsewhere or not.
The search (Ctrl+K) looks at what the overview and the list of clients have, so it needs no route of its own.
Filters and the order of a list are in the hash too. An open dialog has an entry of its own in the history (`back.ts`), so that the back button only closes it, and a form
asks before it throws away what was typed.

For screen readers, only what is new or failed is announced, and not again with each poll: `News` for a text that appears by itself, `announce` for
what an action did, `ErrorNotice` for errors. Other notices are just text. When what had the focus goes away, the place it was in gets it (`focus.ts`).
In the list, a router that is offline only shows why it may be gone, or what waits for it, as nothing else can happen until it is back.

Charts have a slider for their values, a summary, and can be tables. Their lines differ in more than the color.

It can be installed on a phone, but there is no service worker: an old portal from a cache would talk to a new server. After an update of the
server, an open page says that it is old, by the `portal-build` header.

### Access

- An `invitation` is for an address, an `account` for a person, known by the id at their login provider, together with its issuer. Only a login with the address, after it was invited,
  turns one into a membership. Addresses get new owners, and a stranger's org can look like one's own, so whoever has an org already is asked.
- With sign-ups on, tenants are strangers who share a database: charts are limited per org, and there are generous limits on how much each can store.
- Admins of the server come from its settings, not the database, so nobody can make themselves one through the portal.
- The provider's token is not checked for a signature, because the server gets it from the provider itself. That avoids fetching and caching keys.
- There is one provider at a time (`oidc.rs`), as each decides who owns an address. Sessions from the one before end. An address counts if the provider
  says that it was checked, or if the server's settings say that nobody can choose their own.
- API keys belong to an org, not a person, and can never decide who has access. Only their hash is stored. Whoever removes a person sees which keys they created, and can remove these too.
- Sessions are in the database, so removing someone works at once, and so does logging out everywhere. The server only looks at who is asking once it has all of a
  request. Otherwise, someone could begin one, such as an invitation for themselves, and finish it after they were removed.
- Removing someone also removes an open invitation of theirs to the org, or the next login would bring them back.

**Some sites only** (`site_member`): an admin can make someone viewer or editor of single sites. Everything else does not exist for them, and no answer
says that there is more. Members with a role for the org are not affected.

- **Closed unless opened:** `require_org` refuses them every route that is not in `FOR_SOME_SITES` (`auth.rs`). `SiteId` and `DeviceId` check the site and their
  role there, with the same answer for what is elsewhere and what is nowhere. Lists go by `Access::sites`.
- **Theirs:** the settings, routers, tokens, events, clients and outages of these sites, review and applying, and replacing or moving a router if they edit both sites.
- **Not theirs**, because it is about several sites: adding, removing and renaming sites, as names are unique, blueprints, copying, connections, metrics for Prometheus,
  notifications, people and keys. The portal does not show these, nor that a site has a blueprint.
- **A change that also goes to other sites** is not theirs to decide about, nor can they stop it by changing its first router (`rollout::check_own`). They do see that
  their router waits or was cancelled because of another one, but not of which.
- **A router that comes from another site** brings its history along. They only get what is from since then: revisions, charts, outages and daily totals. A trigger
  notes the time in `device.came_at`, so it also counts if an older server moves the router. Until someone applies the settings of the new site, the config that the
  router reports is still that of the old one, without passwords.
- **The window of a site** cannot be changed by them while the first router of a change is there and routers elsewhere wait for it.
- **Which networks a router shares with the tailnet**, and whether it uses those of others, is not theirs either, as with connections. That also goes for going back to a
  revision with others, but not for a change on trial. The rest of Tailscale is theirs, as is being an exit node, which is about their own line.
- What the tailnet has is hidden, as it is mostly routers of other sites. An overlap with one is still a warning, without a name.
- Whoever loses the last of their sites loses access, and is not left with all or with nothing. The same goes for invitations.
- **API keys stay for the whole org.** Programs mostly look at all of it, and only admins make keys. Whoever gets less access may still know a key they made, so the portal
  offers to remove these.
- **Going back:** these people are not in `member`, so a server that does not know about this treats them as strangers. An invitation of theirs has a role that `member`
  does not take. `mise run previous` tries both with the last release. If that one removes anyone, it also forgets them, and they need a new invitation.

## Security

A compromised server can reconfigure every router, so limit what it can ask for:

- No remote shell and no arbitrary exec in the protocol. It can only have Tailscale installed, from OpenWrt's own repositories or this one's releases, what is on the agent's list for config that needs it, and a newer OpenWrt of the same release line, from its build service.
- It could still open the firewall, ask for Wi-Fi passwords, or bring routers into a tailnet of its own. That is the price of managing these.
- Someone on the router can forbid all changes, Tailscale, or handing out Wi-Fi passwords, in its `/etc/config/openwrt-mgmt` (`limits.rs`). The agent
  enforces that and the server only knows it, to say so earlier. If the file cannot be read, everything is forbidden, but Tailscale stays as it is. A test that is running still ends as usual.
- The agent has its own allowlist of UCI packages **and options**. Some UCI options run scripts (firewall includes, for example), so a package allowlist alone is not enough.
- Settings and revisions contain passwords and keys. They are encrypted like webhooks, with `ENCRYPTION_KEY` held outside the database, and the portal never gets the keys back, not even in diffs.
  The key can be changed while the server runs (`rekey.rs`), which knows every encrypted column.
- Actions and images in CI are pinned by commit and digest, so nobody can change a build by moving a tag. Dependabot proposes new ones every month.
- Agents get new versions from this repository's releases, not from the server. Once their checksums have to be signed, access to the releases alone is not enough either.

## Phases

Each phase ends with something usable.

**0. Prove the dangerous part.** Agent on an OpenWrt 25.12 VM and one real MIPS router, no portal.
Status: works in the VM, with 1.6 MB RSS on x86-64, and the agent runs on a big-endian MIPS and an ARMv7 router. Left: a revert on one of them.
Done when: a config that kills WAN reverts by itself, also after power is pulled at each step of the transaction; size and RSS are measured on the router.

**1. Enrollment and inventory.** Protocol, device keys, tokens, approval, online/offline, device list.
Status: works in CI, with the package installed, upgraded and removed on the VM. Packages are not signed until phase 3.
Done when: a new router appears after installing one package and entering one token, and reconnects after server and router restarts.

**2. Config.** SSIDs and radios first, then DHCP reservations, then networks/VLANs (the riskiest, so last). Diff preview, revisions, drift, revert.
Status: works in CI against the real agent, and the rendered networks on the VM, including the way back. Left: Wi-Fi and VLANs between routers on real hardware.
Done when: a site-wide SSID change lands on all devices, and a broken one reverts and is reported.

**3. Agent upgrades and staged rollout.** One device, then all; stop on first failure. Needed before relying on this for remote sites.
Status: works on the VM, with a wrong release and a power cut, and on real MIPS and ARMv7 routers. Left: signatures.
Done when: a deliberately broken agent release stops at the first device and that device recovers.

**4. Visibility.** Clients, leases, radio stats, alerts for offline and failed applies.
Status: done, with charts of the last 30 days, a list of all clients, and alerts through Prometheus or a webhook. Signal and scans work with simulated radios on the VM. Left: what real Wi-Fi drivers report about them.

**5. More users.** OIDC, roles per org/site, org UI, backup/restore drill, threat-model review.
Status: login with Google or another provider, orgs, roles for an org or for single sites, and API keys work. The restore drill runs in CI. Left: a restore with the Helm chart on a real cluster.

**6. The whole router.** Its state and config, changes to it, import into a site, Tailscale.
Status: works on the VM, including the installation of Tailscale, and in tests with routers set up like a real pair without a `lan`. The small Tailscale
also works on an emulated big-endian MIPS with 128 MB of RAM and 8 MB of JFFS2, as an exit node in a tailnet of Headscale. Left: a change on a real router, and a login to a real tailnet.

**Not now:** 802.11v (the default `wpad` cannot do it), WireGuard mesh, RADIUS, captive portal, OpenWISP import.

**Left out: LuCI without a warning in the browser.** An authority for each org, which admins install once, would sign a certificate for each router. It
would fit into the agent, which makes certificates already. But the risk is not worth it:

- Private addresses are not unique, and that cannot be limited. People open LuCI at `192.168.1.1`, so whoever takes the key of one router can pose as
  that address to these admins in any other network, until the certificate ends.
- Whoever has the server could pose as any private service to the computers of the admins, such as their storage or the intranet of a customer. Today, they
  only get at the routers. With sign-ups on, strangers would have to install an authority of whoever runs the server.
- For all who did not install it, it gets worse: a browser can remember an exception for one certificate, but not for those that are renewed again and again.
  Routers that were offline for long come back with one that has ended.
- A mistake in replacing the certificate takes away LuCI, which is the way in if all else fails.

If it is needed after all, then with certificates that browsers know already, for names below a domain of the server. Nobody would have to install anything.

## Testing

- Portal: type checks, API tests and a few unit tests (`web/tests`), and the main paths in Chromium as wide as a desktop and in WebKit, which iPhones have, as wide as a phone (`web/tests/browser`). `access.spec.ts` uses them with the keyboard only, at 400%, and listens to what is announced. Its server is a fake one, so the API tests have to show that the real one answers like that.
- Renderer: golden files, settings in and UCI out.
- Going back to the last release: CI starts it on an empty database, then the server of the commit, then the last release again (`mise-tasks/previous`). Each has to show
  the sites that were added so far. There are no routers in it.
- Restoring a backup: `mise run restore` loses the database with a real agent connected, and restores an older one with the commands of the README, which it compares. The
  key is missing, wrong and changed, one change was on trial and another one queued, and one router is newer than the backup. The part of the chart for CloudNativePG is only rendered.
- Transaction: fault injection at every step, in CI against an OpenWrt VM.
- Wi-Fi: simulated radios on the VM show what the tools print. Drivers need real hardware.

## How much one server carries

`mise run fleet` starts the real server and 500 simulated routers of one org, in 50 sites. It takes four minutes and is no part of a release. Measured
2026-12-24 on 16 shared cores, with everything on one machine, a local Postgres 15 that does not wait for its disk, and 240 measurements per router and
minute. So a real database is slower, but there is much room:

| | median | slowest |
|---|---|---|
| All connect at once | 0.2 s | 1.2 s |
| All are back after the server was away for 3 s | 4.5 s | 4.8 s |
| Confirming a config that 499 routers test at once. They wait for 120 s | 0.2 s | 0.3 s |
| Applying a change to all, until it is queued | 0.3 s | |
| The overview, which an open portal asks for every few seconds | 0.09 s | 0.1 s |
| The same if every site has to be planned again | 0.2 s | |
| Chart of a month for one router | 4.8 s | 5.3 s |

A quiet minute takes 2% of one core and 190 MiB of memory for the server, and adds 1.5 MiB to the database. That is about 130 MB per router in 30 days, more than
real routers with fewer interfaces need. So the disk is what fills up first. The charts of a month are the slowest by far, and were twice as slow before this was
measured. If they matter one day, hourly averages would help.

## Open questions

- Router models, flash and RAM. Decides the test hardware and whether the size budget is tight enough.
- Number of routers and sites, and whether anyone else will be a tenant.
