# openwrt-mgmt

Self-hosted portal for managing a fleet of OpenWrt routers. The rule above all others: a config push must never strand a remote router.

Status: the router agent applies config and reverts it if the router loses contact. Routers enroll with a token and show up in the portal, but the portal cannot configure them yet. See [the plan](docs/plan.md).

## Development

Install [mise](https://mise.jdx.dev) and a C compiler. The VM test also needs QEMU (`apt install qemu-system-x86`).

```sh
mise install
mise run lint
mise run web                # build the portal, needed before a plain `cargo build`
mise run test               # needs Postgres in DATABASE_URL, with a role that may create databases
mise run agent build x86_64 # or mips, mipsel, aarch64
mise run e2e                # OpenWrt in QEMU: lose WAN, lose power, recover
```

For a database: `docker run -d -p 5432:5432 -e POSTGRES_PASSWORD=postgres postgres:18-alpine`, then
`export DATABASE_URL=postgres://postgres:postgres@localhost/postgres`.

`mise run web-dev` serves the portal with live reload. It expects a server on port 8080 with `PUBLIC_URL=https://localhost`.

`cargo run -p openwrt-mgmt-server` prints the settings the server needs. It speaks plain HTTP, so put a reverse proxy
with TLS and WebSocket support in front, and do not expose it directly.

Pushing a `vX.Y.Z` tag runs the tests, then publishes the agent for all architectures.
The archives are for first installs: unpacking one over an existing install resets `/etc/config/openwrt-mgmt`.
