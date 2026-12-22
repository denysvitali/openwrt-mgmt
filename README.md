# openwrt-mgmt

Self-hosted portal for managing a fleet of OpenWrt routers. The rule above all others: a config push must never strand a remote router.

Status: the router agent applies config and reverts it if the router loses contact. There is no server or portal yet. See [the plan](docs/plan.md).

## Development

Install [mise](https://mise.jdx.dev) and a C compiler. The VM test also needs QEMU (`apt install qemu-system-x86`).

```sh
mise install
mise run lint
mise run test
mise run agent build x86_64 # or mips, mipsel, aarch64
mise run e2e                # OpenWrt in QEMU: lose WAN, lose power, recover
```

Pushing a `vX.Y.Z` tag runs the tests, then publishes the agent for all architectures.
The archives are for first installs: unpacking one over an existing install resets `/etc/config/openwrt-mgmt`.
