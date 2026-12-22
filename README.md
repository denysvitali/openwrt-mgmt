# openwrt-mgmt

Self-hosted portal for managing a fleet of OpenWrt routers. The rule above all others: a config push must never strand a remote router.

Status: the router agent applies config and reverts it if the router loses contact. There is no server or portal yet. See [the plan](docs/plan.md).

## Development

Install [mise](https://mise.jdx.dev) and a C compiler. The MIPS tests also need QEMU (`apt install qemu-user-static qemu-system-mips`).

```sh
mise install
mise run lint
mise run test
mise run agent build mips   # or mipsel, aarch64
mise run agent test mips    # unit and integration tests under qemu-user
mise run e2e mips           # OpenWrt in QEMU: lose WAN, lose power, recover
```
