# openwrt-mgmt

Self-hosted portal for managing a fleet of OpenWrt routers. The rule above all others: a config push must never strand a remote router.

Status: the router agent applies config and reverts it if the router loses contact. Routers enroll with a token and show up in the portal, but the portal cannot configure them yet. See [the plan](docs/plan.md).

## Development

Install [mise](https://mise.jdx.dev) and a C compiler. The VM test also needs QEMU (`apt install qemu-system-x86`) and Docker.

```sh
mise install
mise run lint
mise run web                # build the portal, needed before a plain `cargo build`
mise run test               # needs Postgres in DATABASE_URL, with a role that may create databases
mise run agent build x86_64 # or mips, mipsel, aarch64
mise run image              # build the server image and check that it starts, needs Docker
mise run e2e                # OpenWrt in QEMU: lose WAN, lose power, recover
```

For a database: `docker run -d -p 5432:5432 -e POSTGRES_PASSWORD=postgres postgres:18-alpine`, then
`export DATABASE_URL=postgres://postgres:postgres@localhost/postgres`.

`mise run web-dev` serves the portal with live reload. It expects a server on port 8080 with `PUBLIC_URL=https://localhost`.

`cargo run -p openwrt-mgmt-server` prints the settings the server needs. It speaks plain HTTP, so put a reverse proxy
with TLS and WebSocket support in front, and do not expose it directly.

Pushing a `vX.Y.Z` tag runs the tests, then publishes the agent for all architectures.

## Deploying the server

Every push to `main` that passes CI publishes `ghcr.io/denysvitali/openwrt-mgmt:main`. The Helm chart in
`charts/openwrt-mgmt` runs it on Kubernetes with a CloudNativePG database. Set `hostname`, create the Secret named in
`secretName`, and bring your own reverse proxy: point it at the Service, or run it in the pod through `sidecars`.

## Installing the agent

Needs OpenWrt 25.12. Copy the package for the architecture in `/etc/apk/arch` from the
[releases](https://github.com/denysvitali/openwrt-mgmt/releases) to the router's `/tmp`, then:

```sh
apk add --allow-untrusted /tmp/openwrt-mgmt-agent-*.apk # not signed yet
```

The portal shows what to run next under "Add router". The same command upgrades the agent and keeps its settings.
A firmware upgrade removes the package but keeps the settings and the router's identity, so install it again afterwards.
