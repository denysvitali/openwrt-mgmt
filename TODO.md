# TODO

What to do next, best first within each part. `docs/plan.md` says how things work and why, this file only what is missing.
Remove an item in the commit that finishes it, and move what is worth knowing to the plan.

Collected on 2026-12-23 by reading the code and comparing with UniFi, Omada, Meraki, OpenWISP, GoodCloud and Tailscale.
**Size:** S is hours, M is days, L is more. **Agent** means that routers need a new agent, so it helps them later. Changes to
the transaction, `agent.rs` or the init scripts need the e2e job.

## Killer features

What would make people choose this, in the order to build it.

- [ ] **Try OpenWrt upgrades on real routers** (S). The VM only has a fake build service. First by hand, on one with little flash, then from the portal.
- [ ] **Allow OpenWrt upgrades with programs on a disk again** (S). Once it is known why one did not come back on 2026-12-24, and one worked on a real router. Then `firmware::problem` only has to refuse agents without the way back to the disk, by their protocol version.

## Switches

- [ ] **Try it on real switches** (S). The files are from a real CSS326, but the agent has only read a fake one. Then compare the portal with the web page of the switch.
- [ ] **Charts of their ports** (M). Traffic and errors, as with the ports of routers. Now there is only what goes on right now.
- [ ] **Switches in the lists and the map of a site** (M). They are only on the page of the router that reads them, and devices behind them do not say so.

## Wi-Fi

- [ ] **Try passwords on real radios** (S). Several on one Wi-Fi, and those that lead to another network, have only run on simulated ones. Best on one from MediaTek and one from Qualcomm, whose drivers differ most.

## The portal

- [ ] **Try it with a real screen reader** (S). Browser tests only cover the keyboard and what the browser tells screen readers. By hand, with VoiceOver on an iPhone and NVDA or VoiceOver on a computer:
  - Charts: swipe up and down on one to go through its values, then "Show as tables".
  - Lists on a phone: does each row still say its columns?
  - Add a router, edit a Wi-Fi, review and apply: is "Done", "Copied" or "Applying" said once, also while a dialog is open?
  - Leave the page of a site open during a rollout: it should only speak when something changes.
  - The largest text size of iOS, and a contrast theme of Windows.

## Security of the server and the releases

- [ ] **Insist on signed releases** (S, agent). Whoever can write releases gets root on all routers. All is there but the keys, which only the owner should make: "Signing releases" in the README. It takes a release between the two steps.

## Left out on purpose

- A remote shell, or a tunnel to LuCI: a compromised server would be root everywhere.
- Band steering: needs another `wpad` and one more service, and replacing `wpad` from afar is risky.
- UPnP: opens ports without an admin. Several internet lines: `mwan3` still needs iptables.
- DDNS: its config can run scripts. Tailscale covers most of it.
- Speed tests against our server: they would measure its line.
- TOTP or passkeys of our own: a login provider does it better. Translations: until someone asks.
