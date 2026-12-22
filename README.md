# openwrt-mgmt

Self-hosted portal for managing a fleet of OpenWrt routers. The rule above all others: a config push must never strand a remote router.

Status: the router agent applies config and reverts it if the router loses contact. There is no server or portal yet. See [the plan](docs/plan.md).

## Development

Install [mise](https://mise.jdx.dev) and a C compiler. The cross and VM tests also need QEMU (`apt install qemu-user-static qemu-system-mips qemu-system-x86`).

```sh
mise install
mise run lint
mise run test
mise run agent build x86_64 # or mips, mipsel, aarch64
mise run agent test mips    # unit and integration tests under qemu-user
mise run e2e x86_64         # OpenWrt in QEMU: lose WAN, lose power, recover
```

Pushing a `vX.Y.Z` tag builds, tests and publishes the agent for all architectures.
The archives are for first installs: unpacking one over an existing install resets `/etc/config/openwrt-mgmt`.
