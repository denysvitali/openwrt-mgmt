# openwrt-mgmt

Design and phases: `docs/plan.md`. Keep it current when a decision changes. Commands: `README.md`.

- Never strand a router. Changes to `crates/agent/src/store.rs`, `agent.rs` or the init scripts need the e2e job to pass.
- MIPS big- and little-endian are release-blocking. No `AtomicU64`, and check new agent dependencies for it.
- File operations in a transaction go through `fsops`, so the power-loss test covers them.
- New UCI options the server may set go into `crates/proto/src/policy.rs`, which the agent enforces. Leave out anything that runs scripts or loads files. Other options and passwords are reported without a value.
- Agent budget: 3 MiB stripped, 8 MB idle RSS.
- Site settings never touch `lan` or `wan`. Only an admin's edits to one router (`edits.rs`) do, option by option. Rendered config must stay the same once applied, or every router shows changes forever.
- Orgs must never reach each other. Handlers take `SiteId` and `DeviceId`, not raw ids, and lists filter by `org_id`. New routes go into the list in `crates/server/tests/accounts.rs`.
- What routers send is untrusted: limit and clean it before storing it.
- Migrations are append-only once released.
- The version in `Cargo.toml` is what the server tells all routers to install. Change it only together with a release.
- `proto/opentelemetry` is copied, do not edit it.
- Changes to `agent.proto` and `settings.proto` (stored in the database) stay wire compatible. `portal.proto` is used by programs with API keys, so avoid breaking changes.
- The portal is React with Mantine in `web/`, included in the server binary. Use its components and props before adding to `style.css`, check phones and dark mode, and keep other dependencies few. It should look like UniFi: lists are a `List`, states a `Status`, editing happens in a `Dialog` at the side, and blue is only for what can be clicked or measured. No `light-dark()` in the CSS, the bundler breaks it. A new option of a router is usually one more `Field` in `web/src/router/`.
- Tests, e2e included, run natively only. Other architectures are cross-compiled only for a `vX.Y.Z` tag, which must match the version in `Cargo.toml`.
- Prefer CI over local runs for anything heavy. Every workflow job uses `runs-on: namespace-profile-basic`.
