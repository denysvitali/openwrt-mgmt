# TODO

What to do next, best first within each part. `docs/plan.md` says how things work and why, this file only what is missing.
Remove an item in the commit that finishes it, and move what is worth knowing to the plan.

Collected on 2026-12-23 by reading the code and comparing with UniFi, Omada, Meraki, OpenWISP, GoodCloud and Tailscale.
**Size:** S is hours, M is days, L is more. **Agent** means that routers need a new agent, so it helps them later. Changes to
the transaction, `agent.rs` or the init scripts need the e2e job.

## 1. Fix first

Found by reading and checked in the code, but not reproduced. Each starts with a test that fails.

- [ ] **A revert can leave the bad config running** (M, agent). `reload()` in `agent.rs` kills `reload_config` after 30 s. If that happens
      after it announced the change but before it wrote `/var/run/config.md5`, the reload after the revert sees no difference and
      announces nothing: old files, new network, router gone until someone restarts it. Remember in `/tmp` which packages are owed a
      reload, announce exactly those after a revert, and retry until it worked.
      *Done when* a reload command that hangs halfway still ends with the old network running, also in the VM.
- [ ] **A router that dies in an agent update does not stop the others** (S). `updates::next` only holds back if the first one *reported* a
      failure. If it stays silent, the next router gets the same version after 20 minutes, and so on. Hold back while a router that was
      told to update was not seen since. Show "Did not come back after the update", with an alert.
      *Done when* a test with a silent first router tells nobody else, and an admin can go on anyway.
- [ ] **Radios with an option we do not know cannot be managed** (M). `render.rs` adopts a radio with all its options, and the agent refuses
      any that is not in `policy.rs`, such as `noscan` or `distance`. So every revision with Wi-Fi fails on that router. Send radios as
      a `patch` with only what we set. Routers that are managed already must not show a change because of it.
      *Done when* a radio with an unknown option can be changed and reverted, and keeps the option.
- [ ] **A config sent during an agent update is reverted** (M, agent). Installing the package restarts the agent in the middle of the
      confirmation, and the failure cancels the rollout for all others. The agent has to look for `txn/` again right before it installs,
      and `fleet::next` has to wait while an update runs, for a limited time.
- [ ] **The review does not say what a firewall change opens** (S). It shows "Adds the port forward X", without port or target, and never warns.
      Going back does not help, as the router still reaches us. Say "Lets the internet reach 192.168.1.20 on TCP 443", and warn about access
      to the router itself, a WAN zone that accepts everything, and guests who reach the LAN.
- [ ] **After restoring a backup, the portal may say that nothing is to apply** (S). `fleet::plan` never compares `applied_revision` of the
      router with the newest revision in the database. If they differ, treat what the router has as unknown.
- [ ] **One bad address of the server keeps routers away** (S, agent). `conn.rs` tries the next address only if TCP fails, not if TLS does.
      Behind a broken IPv6 line, a router with working IPv4 stays offline. An address works once the challenge arrived, within one deadline for all.
- [ ] **Importing a Wi-Fi drops its protections silently** (S, agent). A MAC filter, passwords per device or a client limit are not even
      reported. Refuse the first two, and list the rest as not taken over.
- [ ] **Edits made on the router while a config is staged get lost** (S, agent). `store.rs` reads a file, writes copies, then renames over it.
      Compare again right before the first rename. If an edit came during the test and is reverted, keep a copy.
- [ ] **"Devices cannot reach each other" promises too much** (S, agent). It only holds on one band of one router. Correct the text now, then
      add `bridge_isolate` for the other band.
- [ ] **Links from alerts get lost** (S). The Google login ends on the router list, and a router of another org shows the list without a word.
      Keep the target through the login, put the org into the link, and say "This router is not here".
- [ ] **Charts hide short problems** (S). A minute without any connection is 0.6% loss in the month view. Send the highest value too, which the query
      has already, and draw it as a faint band. Show `ping.time.longest`, which we store and never use.
- [ ] **The alert for failed agent updates may never fire** (S). Each retry resets its hour. Store since when it fails.

## 2. Killer features

What would make people choose this, in the order to build it. The first one makes all others safer.

- [ ] **Changes that undo themselves if the people do not come back** (M). *The one nobody else has.* Meraki and OpenWISP go back if the
      *router* loses its server. A wrong Wi-Fi password or VLAN leaves the router online and the site dead, and today the rest of the
      rollout follows at once (`fleet::react`). We already know who was there before.
  - [ ] Hold the rollout after the first router until enough of its clients are back, 5 minutes by default. Otherwise pause, with "Continue" and "Go back".
        Prefer a first router that has clients.
  - [ ] Opt-in when applying: "Go back unless I keep it within 15 minutes / 1 hour / 24 hours". This is a normal restore from the history.
  - [ ] Keep the awaited clients in the database, as they are lost when the server restarts.
  - [ ] Count devices on a cable too, as a hint, because they sleep.
  - Phones leave at night and change their address, so going back by itself is never the default.
- [ ] **OpenWrt upgrades from the portal** (L, agent). The largest gap: all others have it, and we only show that a router has a root hole.
  - [ ] First, the agent has to survive an upgrade (M). Today it is gone afterwards, and with it the router. Keep its package and a script for the first
        boot. *Done when* e2e runs a real `sysupgrade` and the router returns with its key and config.
  - [ ] Show which upgrades there are, and whether an image can be built. Read only.
  - [ ] Upgrade by version number, never by URL. One router per model first, within a release line, never automatic at first.
  - Most routers have one firmware slot, so there is **no way back**. The portal has to say so. Start with models that have two.
- [ ] **Notifications without Prometheus** (M). Orgs on a shared server cannot get any alert today. One webhook per org, with formats for ntfy, Slack
      and Discord, for what the Helm chart alerts about. One message when it starts and one when it ends, one per site if the power fails, also
      across a restart of the server. *Decision A below.*
- [ ] **What happened last night?** (M). Two append-only tables, both cleaned before storing and limited per org.
  - [ ] Outages with a likely cause: uptimes in the first report tell a power cut from a dead line and from our own downtime. Shade them in the charts, and show the availability.
  - [ ] Events: applied, failed, updated, restarted, new address, approved, removed, invited, settings saved and by whom. Never values. They outlive the
        router. Mark them in the charts. This is the audit log too.
- [ ] **Blueprints** (L). Ten sites with the same Wi-Fi mean typing a new password ten times. Shared settings per org, with single parts changed per
      site, and one review of what changes on every router, which others do not show. Start with "Copy settings from another site" (S).
      Only after rollouts wait for clients. Section names must not change, or networks are torn down.
- [ ] **Replace a broken router** (M). "Takes the place of ..." when approving: takes over role, networks, radios and edits, and lists what does not
      fit. The same for moving a router to another site. Archive the old one instead of deleting its history.
- [ ] **Connect sites with one switch** (M, agent). Tailscale is there, but each router is set up by hand, and overlapping subnets are found by
      failing. Choose sites and networks, check for overlaps, fill in the settings, review. Then show which pairs work and which routes wait for approval.
- [ ] **A channel plan for the site** (L, agent). First, routers report which channels they may use (M): today the portal offers channel 149 in
      Europe, and the Wi-Fi stays off without a word. Then scan one router after the other and propose channels, which an admin accepts and reviews.

## 3. Wi-Fi

- [ ] **Notice Wi-Fi that should be on the air but is not** (S). Compare the applied revision with what is reported, after 12 minutes for the radar check. With an alert.
- [ ] **Fast roaming** (S). 802.11r and k, one switch per Wi-Fi, off by default. The policy allows them already. Not 802.11v: OpenWrt's default `wpad` seems to lack it.
- [ ] **Choose which routers a Wi-Fi is on, and the transmit power** (S). Store what is left out, so that new Wi-Fi still goes everywhere.
- [ ] **Block or disconnect a client** (M, agent). Say that phones change their address, so it is no security.
- [ ] **Several passwords on one Wi-Fi** (L, agent). Take access from one person without a new password for all. WPA2 only. Later, each with its own network. Try on real hardware first.

## 4. Networks and security of the routers

- [ ] **Who reaches whom** (S). A network can be closed to the LAN, but "the LAN reaches the cameras, not the other way around" and "no internet" are missing. What is rendered for existing sites must not change.
- [ ] **What is open to the internet, for all routers** (M). SSH, LuCI, forwards to devices that are gone. Shares its rules with the warnings in the review. Say "cannot tell" where an option comes without a value.
- [ ] **IPv6 for the networks of a site** (M). They only have IPv4. Off for existing ones. Test guest to LAN over IPv6, as nothing but the zone protects it.
- [ ] **Filter ads and malware per network** (M). Choose a DNS service or an own one such as a Pi-hole, optionally also for devices that bring their own. No lists on the router, they need memory.
- [ ] **Pause a device, and rules by time** (M, second half needs the agent). As firewall rules, so it works for cables too.
- [ ] **A port for a network of the site** (L). "Port 3 is for the camera." Never the uplink, never the last port of the LAN, and warn if a managed router is behind it.
- [ ] **Traffic shaping against lag** (L, agent). SQM with cake: two numbers. We measure the delay already, this would fix it. *Decision B.*
- [ ] **WireGuard** (L, agent). For those without Tailscale, single tunnels only. Keys are made on the router and in the browser. *Decision B.*

## 5. Monitoring

- [ ] **The system log on request** (M, agent). Fixed command, editors only, not stored. Second step: keep the last lines before a revert, so that one sees why. Must never delay the revert.
- [ ] **Traffic of each client over time** (M, agent). "Who is using up the line?" Wi-Fi only. About a third more storage for clients.
- [ ] **Daily totals for a year** (M). Data used per month, for LTE and metered lines, and availability for customers. CSV.
- [ ] **Watch connections, storage, memory and cables** (M, partly agent). A full connection table looks like a dead line. Reported already, but without history or alert.
- [ ] **Prometheus metrics for one org, with an API key** (S). The current address shows all orgs and has no login.

## 6. Running a fleet

- [ ] **More ARM and MIPS package names** (S). ARMv7 is only published as `arm_cortex-a15_neon-vfpv4`, so routers with a Cortex-A7 or A9 find no package. The binary is generic. Check each name in OpenWrt's index, and leave out chips without FPU.
- [ ] **Apply later, and a window per site** (M). Also for agent updates. Only together with notifications and changes that undo themselves, as nobody watches at night.
- [ ] **Restart a router** (S, agent). One fixed message, refused while something is being applied, limited in the agent too.
- [ ] **An API for scripts** (M). Adding a site returns nothing and ignores duplicates silently. Then tokens for several routers that can be revoked, and a file for prepared images. Approval stays.

## 7. The portal

- [ ] **Routers and the rollout on the page of a site** (M). After "Apply" the dialog closes and nothing shows what happens. "1 of 6 done, X goes first", or why it failed.
- [ ] **Say everywhere that changes wait** (S). A fixed address from the Clients page looks done, but no router has it. The bar belongs on every page.
- [ ] **Do not lose filters and forms** (M). Back should return to the filtered list and close dialogs. Escape or a tap outside should not throw away a form.
- [ ] **Search from anywhere** (M). Routers, clients, sites and pages, with Ctrl+K. Find MAC addresses however they are written.
- [ ] **Guide new admins** (M). Add a router, choose its role, import or add Wi-Fi, review. Only the README explains this order.
- [ ] **Accessibility** (M). Why a version is orange is only in a tooltip that phones never show. Lists lose their table roles on phones, charts need a pointer, all routers have the same page title.
- [ ] **Lists that sort** (M). What needs attention first, weakest signal, most traffic. Render 100 rows first.
- [ ] **Install on a phone, survive a crash** (S). A manifest and icons, an error boundary, a note when the server was updated. No service worker, an old cached portal is a footgun.
- [ ] **How routers are connected** (M). A tree with ports, not a free map. The bridge tables are there. Reverses "Not now: topology map".
- [ ] **Open LuCI** (S). A link to the address in the tailnet or LAN. Never a proxy through the server: LuCI is a root shell.

## 8. Security of the server and the releases

- [ ] **Sign releases** (M, agent). Package and checksum come from the same place, so whoever can write releases gets root on all routers. Ed25519 with `ring`, two keys in the agent, one of them offline. Publish signatures a release before the agent insists on them, also for Tailscale and the fallback.
- [ ] **Pin actions and images** (S). By commit and digest, with a bot for updates and a check for known holes. Before signing, or we sign what a moved tag brought in.
- [ ] **Any OpenID Connect provider** (M). Authentik, Keycloak, Entra. Brings 2FA without us building it.
- [ ] **Change `ENCRYPTION_KEY`** (S). Today that means losing all settings. Accept the old one next to the new one, and encrypt again at the start.
- [ ] **Limits for handshakes and status messages** (S). One router can cost all others the database. Too tight is dangerous: who cannot get through while a change is tested goes back.
- [ ] **Take back access** (S). Offer to delete the keys of someone who is removed. "Log out everywhere".
- [ ] **Limits set on the router** (M, agent). "Only monitor", "no Tailscale", "never send Wi-Fi passwords", which the server cannot change. Good for trying this out.
- [ ] **Roles per site** (L). Once someone needs it, as it touches what keeps orgs apart.
- [ ] **A NetworkPolicy in the Helm chart** (S). Off by default.

## 9. Engineering

- [ ] **Look up series in one query** (S). After a restart of the server, each router causes about 200 commits before its first measurement is stored, in the same 10 connections that confirmations need.
- [ ] **Do not plan all routers all the time** (M). Each open tab renders the config of the whole org every 5 s, and so does each scrape of `/metrics`, which does not need it. Previews and applying must stay fresh.
- [ ] **A simulated fleet** (M). Nobody knows how many routers one server carries. 500 routers, a restart, the slowest confirmation, month charts. On demand, not before releases.
- [ ] **Go back to the previous server** (M). It refuses to start after a newer migration. Allow it, and test old, new, old in CI.
- [ ] **Check memory in the VM test** (S). The plan says that CI enforces 8 MB, but it only prints the number.
- [ ] **A browser test** (S). The portal has none. One run through the main pages on phone and desktop with a fake API would do.

## Decisions for the owner

- **A. May the server send messages itself?** The plan leaves that to Prometheus. Recommended: yes, for webhooks. HTTPS only, no private
  addresses, no redirects, limited per org, as tenants could use it to reach into the server's network. Google is then no longer the only connection out.
- **B. May the server have more installed than Tailscale?** Recommended: only a fixed list inside the agent, starting with SQM. Without it, SQM and WireGuard are off the table.
- **C. OpenWrt upgrades without a way back?** Recommended: yes, but only by hand for each router, and after the agent survives them.

## Left out on purpose

- A remote shell, or a tunnel to LuCI: a compromised server would be root everywhere.
- Band steering: needs another `wpad` and one more service, and replacing `wpad` from afar is risky.
- UPnP: opens ports without an admin. Several internet lines: `mwan3` still needs iptables.
- DDNS: its config can run scripts. Tailscale covers most of it.
- Speed tests against our server: they would measure its line.
- TOTP or passkeys of our own: a login provider does it better. Translations: until someone asks.
