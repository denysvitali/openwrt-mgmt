# openwrt-mgmt

Design and phases: `docs/plan.md`. Keep it current when a decision changes. Commands: `README.md`.

- Never strand a router. Changes to `crates/agent/src/store.rs`, `agent.rs` or the init scripts need the e2e job to pass.
- MIPS big- and little-endian are release-blocking. No `AtomicU64`, and check new agent dependencies for it.
- File operations in a transaction go through `fsops`, so the power-loss test covers them.
- New UCI options the server may set go into `policy.rs`. Leave out anything that runs scripts or loads files.
- Agent budget: 3 MiB stripped, 8 MB idle RSS.
- The server never renders `lan` or `wan` sections. Rendered config must stay the same once applied, or every router shows changes forever.
- Orgs must never reach each other. Handlers take `SiteId` and `DeviceId`, not raw ids, and lists filter by `org_id`. New routes go into the list in `crates/server/tests/accounts.rs`.
- What routers send is untrusted: limit and clean it before storing it.
- Migrations are append-only once released.
- The version in `Cargo.toml` is what the server tells all routers to install. Change it only together with a release.
- `proto/opentelemetry` is copied, do not edit it.
- Changes to `agent.proto` and `settings.proto` (stored in the database) stay wire compatible. `portal.proto` is used by programs with API keys, so avoid breaking changes.
- The portal is React in `web/`, included in the server binary. Keep its dependencies few.
- Tests, e2e included, run natively only. Other architectures are cross-compiled only for a `vX.Y.Z` tag, which must match the version in `Cargo.toml`.
- Prefer CI over local runs for anything heavy. Every workflow job uses `runs-on: namespace-profile-basic`.
