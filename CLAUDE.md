# openwrt-mgmt

Design and phases: `docs/plan.md`. Keep it current when a decision changes. What is next: `TODO.md`. Remove what is done. Commands: `README.md`.

- Never strand a router. Changes to `crates/agent/src/store.rs`, `reload.rs`, `agent.rs` or the init scripts need the e2e job to pass.
- MIPS big- and little-endian are release-blocking. No `AtomicU64`, and check new agent dependencies for it.
- File operations in a transaction go through `fsops`, so the power-loss test covers them.
- New UCI options the server may set go into `crates/proto/src/policy.rs`, which the agent enforces. Leave out anything that runs scripts or loads files. Other options and passwords are reported without a value. Packages that config needs are only those of `policy::Feature` there.
- Agent budget: 3 MiB stripped, 8 MB idle RSS.
- Small routers run the Tailscale of `tailscale/go.mod`, and only get a newer one with the agent. So look for one before each release, and check its size with `mise run tailscale mips`: it has to fit on 16 MB of flash, next to an update of the agent.
- Site settings never touch a router's own networks, only an admin's edits to one router (`edits.rs`) do, option by option. Not every router has a `lan`: ask `own.rs`.
- Rendered config must stay the same once applied, or every router shows changes forever. What it takes from the router's own config is stored with the revision (`render::replaced`), so that `history.rs` can bring it back.
- Orgs must never reach each other. Handlers take `SiteId` and `DeviceId`, not raw ids, and lists filter by `org_id`. New routes go into the list in `crates/server/tests/accounts.rs`, and each change leaves an event (`events.rs`).
- Some people only see some sites, and nothing may tell them about others. Routes are closed to them until they are in `FOR_SOME_SITES` (`auth.rs`), which says what to check first.
- What routers send is untrusted: limit and clean it before storing it.
- Switches with SwOS are only read, never changed. The agent sends their files as they are, `swos.rs` in the server interprets them.
- What the database makes the server do by itself later has to end after restoring a backup (`backup.rs`), as routers went on without it.
- Migrations are append-only once released, and the last release must still work after them, so that one can go back to it. Add columns with a default, and remove or rename only what the last release does not use.
- You may always cut a new version, without asking. Once CI with e2e is green: change the version in `Cargo.toml`, tag that commit `vX.Y.Z` and push both at once. The server tells all routers to install the version in `Cargo.toml`, so never change it without a release.
- Every commit on `main` that changes the agent becomes a rolling version such as `0.3.0.7` (`mise-tasks/rolling`), which sites that opted in install right after CI. So `main` always has to be fit for real routers.
- `proto/opentelemetry` is copied, do not edit it.
- Changes to `agent.proto` and `settings.proto` (stored in the database) stay wire compatible. `portal.proto` is used by programs with API keys, so avoid breaking changes.
- The portal is React with Mantine in `web/`, included in the server binary. Use its components and props before adding to `style.css`, check phones and dark mode, with two routers as well as with many, run `mise run browser`, and keep other dependencies few. It should look like UniFi: lists are a `List`, states a `Status`, editing happens in a `Dialog` at the side, and blue is only for what can be clicked or measured. No `light-dark()` in the CSS, the bundler breaks it. A new option of a router is usually one more `Field` in `web/src/router/`.
- Tests, e2e included, run natively only. Other architectures are cross-compiled only to publish the agent.
- Prefer CI over local runs for anything heavy. Every workflow job uses `runs-on: namespace-profile-basic`.
