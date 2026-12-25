# openwrt-mgmt

Self-hosted portal for managing a fleet of OpenWrt routers. The rule above all others: a config push must never strand a remote router.

Status: the portal shows how routers and their clients are doing, with 30 days of history that includes Wi-Fi signal, interference and packet loss, and keeps their agents up to date. It sets up Wi-Fi,
extra networks with their own VLAN, and fixed addresses for the routers of a site, and can take these over from a router that has them
already. On each router, it shows and changes interfaces, firewall, DHCP and DNS, sets up Tailscale, and shows switches next to it that run SwOS from MikroTik. It says what would change, applies it
to one router first, and every router reverts by itself if it loses contact. All of that has been tested on OpenWrt in a VM. On real
hardware, the agent runs and updates itself on ARMv7 and big-endian MIPS, but has not changed a config yet: start with a router you
can reach. See [the list](TODO.md) for what is missing.

## Development

Install [mise](https://mise.jdx.dev) and a C compiler. The VM test also needs QEMU (`apt install qemu-system-x86`) and Docker.

```sh
mise install
mise run lint
mise run web                # build the portal, needed before a plain `cargo build`
mise run test               # needs Postgres in DATABASE_URL, with a role that may create databases
mise run browser            # use the portal in a browser, with a fake server
mise run agent build x86_64 # or mips, mipsel, aarch64, armv7
mise run tailscale x86_64   # the small Tailscale for routers without room for OpenWrt's package, needs Docker
mise run image              # build the server image and check that it starts, needs Docker
mise run audit              # look for known holes in what we use, also done every week
mise run fleet              # how much one server carries, with 500 simulated routers, needs Postgres like the tests
mise run previous -- ...    # go from the previous server, run by this command, to this one and back, on an empty database, needs Docker
mise run restore            # lose the database and restore a backup, needs Postgres and its tools or Docker
mise run e2e                # OpenWrt in QEMU: upgrade the last release and OpenWrt, lose WAN, lose power, recover
```

For a database: `docker run -d -p 5432:5432 -e POSTGRES_PASSWORD=postgres postgres:18-alpine`, then
`export DATABASE_URL=postgres://postgres:postgres@localhost/postgres`.

`mise run web-dev` serves the portal with live reload. It expects a server on port 8080 with `PUBLIC_URL=https://localhost`.

`cargo run -p openwrt-mgmt-server` prints the settings the server needs. It speaks plain HTTP, so put a reverse proxy
with TLS and WebSocket support in front, and do not expose it directly.

Pushing a `vX.Y.Z` tag runs the tests, then publishes the server, its Helm chart and the agent for all architectures. **Routers install it by themselves** once a
server with that version runs. Push the tag together with the commit that changes the version in `Cargo.toml`:
the `main` image of that commit waits until the release is there.

Between releases, each commit on `main` that changes the agent becomes a rolling version once its tests pass: `0.3.0.7` is the seventh since 0.3.0.
They are in the prerelease `rolling`, and the `main` image offers its own to sites that asked for it under "Agent updates".
`mise run rolling` prints the version of a commit.

### Signing releases

Whoever can change the releases on GitHub gets root on all routers. To prevent that, releases can be signed with a key that routers know. It takes two
steps, and **a release in between**, because a router that insists on signatures also needs them for the version it runs, to be able to go back.

1. `mise run signing-key FILE` makes a key and prints its public half. Make two, and keep the second one offline, for when the first one is lost or
   stolen. Put the content of the first file into a secret of the repository called `SIGNING_KEY`. Whoever can change the workflows can still use it,
   so this protects against a stolen token or a changed release, not against someone who can push. From then on, all versions are signed, and routers do not care. Publish a release, and check that it has a `SHA256SUMS.sig`.
2. After that, add both public halves to `crates/agent/src/release-keys.txt`. Each router insists on signatures once it has an agent with these.

Never change the keys in the file and the secret at once: an agent only takes an update that is signed by a key it knows already. To replace one, add the
new one, wait until all routers have that version, and only then sign with it. If a signature is missing or wrong, a router keeps its agent and says why.
To sign by hand, use `SIGNING_KEY=$(cat FILE) mise run sign VERSION SHA256SUMS`. A mirror also needs the files that end in `.sig`.

## Logging in

People log in with Google, or with [another provider](#other-providers). `ADMIN_PASSWORD` is ignored then. Without either, there is one
password for everyone. To set up Google:

1. Create an OAuth client of the type "Web application" in the [Google Cloud console](https://console.cloud.google.com/apis/credentials),
   with the redirect URI `https://<your host>/api/login/google/callback`. Set `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET`.
2. Put your own address in `ADMIN_EMAILS`. These accounts are in charge of the whole server.
3. The server has to reach `oauth2.googleapis.com` on port 443. Besides that and the database, it only connects to the
   addresses that admins choose for [notifications](#notifications).

Only list addresses you control for good: whoever can log in with them is in charge.

Nobody else gets in until an admin allows their address under Settings. `SIGN_UPS=true` lets in anyone with an account at the provider,
each with an organization of their own.

Organizations are separate: each has its own sites, routers, people and API keys. People can belong to several, as viewer,
editor or admin.

An admin can also let someone see only some sites, as viewer or editor of each. They do not get to know about any others. Adding, renaming and removing
sites, blueprints and connections between sites still take access to the whole organization. API keys always work for all of it.

### Other providers

Any provider with OpenID Connect works, such as Authentik, Keycloak or Entra ID. Two-factor authentication is up to it.

1. Create a confidential client with the redirect URI `https://<your host>/api/login/oidc/callback` and the scopes `openid`, `email` and `profile`.
2. Set `OIDC_ISSUER`, `OIDC_CLIENT_ID` and `OIDC_CLIENT_SECRET`. The issuer is what comes before `/.well-known/openid-configuration`.
   The server has to reach it, with a certificate that browsers trust. `OIDC_NAME` is for the button.
3. Set `ADMIN_EMAILS` as above.

The provider has to say that it has checked an email address, because an address is all it takes to get in. Entra ID does not, nor does Authentik
by default. `OIDC_TRUST_EMAILS=true` lets people in anyway. **Only use it if nobody can choose their own address there**, or they could
take the one of an admin. For Entra ID, use the issuer of your own tenant, and add the optional claim `email` to the ID token.

An account belongs to the provider it was made with. After changing to another one, those in `ADMIN_EMAILS` can log in right away. They have to remove the
others under Settings and allow them again.

## API

Everything the portal does is available to programs. Create a key under Settings, for one organization, with or without the
right to make changes:

```sh
curl -H "Authorization: Bearer owm_..." -H "Accept: application/json" https://mgmt.example.com/api/overview
curl -H "Authorization: Bearer owm_..." -H "Accept: application/json" -H "Content-Type: application/json" -d '{"name": "Office"}' https://mgmt.example.com/api/sites
```

The second one answers with the new site and its `id`. If something is refused, the status is 4xx and the body says why. For an image of OpenWrt that has the
agent, make a token for many routers, here or in the settings of the site. The answer has a `config`, which belongs into the image as
`/etc/config/openwrt-mgmt`. Each router then asks to join, and you approve it. `GET /api/tokens` lists the tokens, and `DELETE /api/tokens/<id>` revokes one.

```sh
curl -H "Authorization: Bearer owm_..." -H "Accept: application/json" -H "Content-Type: application/json" \
  -d '{"name": "Image for shops", "days": 90, "maxRouters": 50}' https://mgmt.example.com/api/sites/1/token | jq -r .config
```

[portal.proto](proto/openwrt_mgmt/portal/v1/portal.proto) lists all requests. JSON follows the usual rules for protobuf: names in
camelCase, and 64-bit numbers as strings.

## Configuring routers

The server needs `ENCRYPTION_KEY` for this, from `openssl rand -hex 32`. It protects the settings, which contain Wi-Fi passwords.
**Keep a copy: without it, the stored settings are lost.** Routers keep working either way.
To start over without it: `UPDATE site SET settings = NULL, blueprint_id = NULL, blueprint_links = NULL; DELETE FROM blueprint; DELETE FROM webhook; UPDATE device SET sealed_settings = NULL; DELETE FROM revision;`

To change the key, set the current one as `ENCRYPTION_KEY_OLD` next to a new `ENCRYPTION_KEY`, and restart. The server encrypts everything again while
it runs, and says in its log once the old one can go. An older server needs the new key too then, and a [backup](#backup-and-restore) from before the change needs the old one.

1. Open a site, set its country, and add Wi-Fi networks, networks and fixed addresses.
2. If the site has several routers, make all but one of them access points, on the page of each router.
3. If a router has no network called `lan`, choose which one is the LAN of the site, on its Network tab. Nothing can be applied before that.
4. Choose "Review changes" and apply them. Saving alone changes no router.

The page of a site without any settings leads through this.

The settings of a site never touch the networks a router has, or anything set up in LuCI, with three exceptions: some options of the
radios that carry a site's Wi-Fi, such as the country, open Wi-Fi networks that would come on air when such a radio is turned on, which
are turned off, and HTTPS for LuCI.
Extra networks travel between routers as tagged VLANs on the LAN.

LuCI, the web interface of the routers, opens with `https://` only. Browsers warn about it, because each router makes its own certificate.
Programs that ask LuCI over `http://` have to use `https://` too, and accept that certificate. To allow `http://` again, use the settings of the
site, or the System tab for a single router.
The menu of a router links to it, for browsers that are in its LAN or tailnet. The server never passes it on.

A router that was set up before can bring its Wi-Fi, networks and fixed addresses to the site: choose "Import to the site" on its page.
Its own Wi-Fi and fixed addresses are replaced in one step once you apply it. Its networks stay as they are, and the site's access points can offer them too.

To keep a device off the Wi-Fi of a site, or only from the internet, find it under "Clients" and choose "Pause or block". A pause can also be for certain times, by the clock of the router. Like any change, this counts once you apply it. It goes by the MAC address,
which phones can change, so it is no protection: for that, change the password. "Disconnect" only takes a device off for a moment.

A Wi-Fi with WPA2 can have more passwords, for example one for each person. Each can lead to another network of the site, so that cameras and phones share one Wi-Fi
but not a network. That needs a radio whose driver supports it, and does not work together with fast roaming or separated devices. So far it was only tested with
simulated radios: join with each password once, and see under "Clients" where the device ends up. Use OpenWrt 25.12.7 or newer, as before that, what is sent to all devices
of such a network, such as IPv6 announcements, can stop reaching some of them after a day.

"Copy from a site" on the page of a site adds the Wi-Fi, networks and country of another one, with the passwords. What a site has already stays as it is.
A blueprint, on the page "Sites", does the same and goes on: its sites follow every change, except for what you change or leave out in one of them.
"Review changes" on its page is about all routers of all these sites. Each network gets a subnet of its own in each site, so that sites can be connected.

The page of a router shows all of its config, and changes it one option at a time. What you do not touch stays as it is on the router.
Undoing a change that was applied already does not bring back the old value. "History" does: there, a router goes back to any earlier
state, also to the one before the first change. Only passwords cannot come back, because the server never gets to see them.

A change reaches one router first. The others wait until at least half of the devices that were on its Wi-Fi are back, or until you press
"Continue". If you could lock yourself out, let the change go back by itself when you apply it: it only stays if you press "Keep" in time.

A change can also start later: at a time, or in the window of the site, which is under its settings. Agents then only update in that window too.
Set up notifications for this, as they say if something goes wrong at night, or if you have to press "Keep".

If a router is broken, add the new one like any other, and approve it. On its page, "Replace a broken router" gives it the site, role, networks, radio
settings and changes of the old one, and says what does not fit. "Move to another site" is there too. Both change the router only once you review and
apply that. The old router stays under "Replaced routers" of the site, with its history. If you repaired it, remove it there, and add it again.

Tailscale is installed from OpenWrt's repositories if the router has 25 MB of free storage. Otherwise, the router gets a smaller build of it, which
takes 4 MB of flash and about 15 MB of memory. With less than 6.3 MB of free storage, that build is in memory too, and the router downloads it again
after each restart. Use an auth key, or log in with the link that shows up after applying. If the router loses this server because of it, it turns
Tailscale off again.

Traffic shaping, under "Network" of a router, keeps calls from lagging while someone else uses all of the line. It takes two numbers, a bit below what a
speed test shows. The router first installs `sqm-scripts` from OpenWrt, for which it needs about 4.5 MB of free storage, as half of that stays free for
agent updates. The package stays when you turn shaping off. To get rid of it, use `apk del sqm-scripts` on the router.

WireGuard, on a page of its own, is for single phones, computers and routers, if you do not want Tailscale and the router has a public address. Set it up and
apply that, which installs it and restarts the router once. Then add devices: the browser shows the config of each only once, as a QR code. What a tunnel
leads to has to be a private network.

## Notifications

Under Settings, an admin of an organization can choose where to send messages: a topic of ntfy, a channel in Slack or Discord, or any program that
takes JSON. There is one when a router is offline for 10 minutes, hot or losing packets, when its memory, storage or
table of connections is almost full, when its cable to the internet got slower, or when a change or an agent update failed, needs
a decision or was stopped because the database was restored, and another one when that is over. If several routers of a site have the same problem, it is one message.
Nobody can tell you like this that the server itself is down.

- The address has to be on the internet and use `https://`. The server connects to it directly, not through a proxy, and refuses private addresses.
  If something in your network trusts the public address of the server, keep in mind that admins of organizations can make it send a `POST` there.
- A protected topic of ntfy needs the token [in the address](https://docs.ntfy.sh/publish/#query-param), as `?auth=...`.
- JSON has the fields `event` (`problem`, `over` or `test`), `problem`, `org`, `site`, `routers`, `since`, `until`, `title`, `text`, `url` and `sentAt`.
  The header `X-Hub-Signature-256` is `sha256=` and the HMAC of the body, as with GitHub. The key is shown once, when you save the address.

## Alerts

For Prometheus, set `METRICS_LISTEN` to get metrics. They need no login, so do not expose that address. If you use the Prometheus Operator, the Helm
chart brings alerts for routers that are offline, hot, almost full, losing packets or on a cable that got slower, changes and updates that failed, changes that wait for a
decision, routers that did not come back after an update, and Wi-Fi that nobody came back to after a change.
`openwrt_mgmt_router_open_to_internet` counts what a router's firewall lets in, if you want to notice new port forwards:

```yaml
metrics:
  enabled: true
  operator: true
  labels: {} # what your Prometheus looks for, such as release: kube-prometheus-stack
```

That address has the routers of all organizations. Those of a single one are at `/api/metrics` of the portal, with an API key of that
organization, for which "viewer" is enough:

```yaml
scrape_configs:
  - job_name: openwrt-mgmt
    scheme: https
    metrics_path: /api/metrics
    authorization:
      credentials: the API key
    static_configs:
      - targets: [mgmt.example.com]
```

## Deploying the server

Each release publishes a Helm chart that runs the server of the same version on Kubernetes, with a CloudNativePG database:

```sh
helm show values oci://ghcr.io/denysvitali/charts/openwrt-mgmt # add --version X.Y.Z for a certain one
helm install openwrt-mgmt oci://ghcr.io/denysvitali/charts/openwrt-mgmt --set hostname=mgmt.example.com
```

The chart in `charts/openwrt-mgmt` runs `ghcr.io/denysvitali/openwrt-mgmt:main`, which every push to `main` that passes CI
publishes. Set `hostname`, create the Secret named in
`secretName` with the keys described in `values.yaml`, and bring your own reverse proxy: point it at the Service, or run it in the pod through `sidecars`.
`networkPolicy` limits who reaches the server, and what it reaches. It is off by default, as only you know where your proxy runs.

If a new version causes trouble, run the one before it again, on the same database. Versions after 0.5.0 accept what a newer one has added there and
say so in the log. They do not know its new settings though, and saving a site or router in the portal drops them. Routers keep their newer agent.
People with access to only some sites cannot get in with 0.6.0 or older. If you remove someone there, invite them again later.

## Backup and restore

Two things have to be kept, **apart from each other**, as together they open all passwords: the database, and `ENCRYPTION_KEY`. The other settings of the
server are easy to make again, but the host in `PUBLIC_URL` has to stay the same, or no router finds the server. Routers need no backup for this: they
go on with the config they have while the server is away.

With a Postgres of your own, make a backup every day, with tools at least as new as the database. The server can run meanwhile:

```sh
pg_dump --format=custom "$DATABASE_URL" >openwrt-mgmt.dump
```

To restore it, stop the server, create an empty database that belongs to the same user, and start the server once this is done:

```sh
pg_restore --no-owner --exit-on-error --single-transaction --dbname="$DATABASE_URL" <openwrt-mgmt.dump
```

Use the same version of the server or a newer one. CI does all of this for each change (`mise run restore`). Do not put an old copy of the disk in place
instead: the server cannot tell that from an ordinary restart, and would go on with what was planned back then.

### After restoring

- **Routers** connect again by themselves and keep their config, also a newer one than the backup knows. "Review changes" says so then, and nothing
  changes until you apply it. Changes that were planned or waiting when the backup was made are cancelled. If one was on trial, it stays. The events and
  the notifications say so. A failover or major upgrade of Postgres looks the same to the server.
- **Routers added after the backup** keep working too, but the server does not know them. Its log names them ("a router that is not in the database"). Choose
  "Add router", run the `uci` commands shown there on the router, and approve it.
- **People, API keys, tokens and routers** that you removed after the backup are back, and so is an address for notifications that you changed. Remove them again
  first. Everyone has to log in again.
- **If the log says that `ENCRYPTION_KEY` does not fit**, it was changed after the backup. Set the key from back then as `ENCRYPTION_KEY_OLD`, as when
  [changing it](#configuring-routers). Until then, routers stay as they are, and what is stored is not touched.

### With the Helm chart

The database can back itself up to an object store such as S3, all the time. This needs CloudNativePG 1.30 or newer, its
[Barman Cloud plugin](https://cloudnative-pg.io/plugin-barman-cloud/docs/installation/) with cert-manager, and an
[`ObjectStore`](https://cloudnative-pg.io/plugin-barman-cloud/docs/usage/) in the namespace of the release, which also says for how long to keep backups:

```yaml
postgres:
  backup:
    objectStore: my-store
```

Keep the Secret with `encryption-key` somewhere else, as it is not in there. `kubectl get backup` shows whether it works. To restore, for a release called
`openwrt-mgmt`, choose another folder for the backups from now on, as the old one has to stay as it is:

```yaml
postgres:
  backup:
    objectStore: my-store
    serverName: openwrt-mgmt-postgres-2 # the next time, count on
  restore:
    serverName: openwrt-mgmt-postgres # the folder so far
    targetTime: "" # or a time before something went wrong, such as 2026-12-24T18:00:00Z
```

```sh
kubectl delete cluster openwrt-mgmt-postgres # with all that is left in it
helm upgrade openwrt-mgmt oci://ghcr.io/denysvitali/charts/openwrt-mgmt --version X.Y.Z -f values.yaml
kubectl wait --for=condition=Ready --timeout=30m cluster/openwrt-mgmt-postgres
kubectl rollout restart deployment/openwrt-mgmt # it has the address and password of the old one
```

`restore` only counts while the database is created, so it can stay. CI only renders this part of the chart. It has not been tried on a cluster, so
do that before you count on it. Without an object store, `pg_dump` works here too, with the address in the Secret `openwrt-mgmt-postgres-app`.

## Installing the agent

Needs OpenWrt 25.12, or 23.05 and 24.10 for [monitoring only](#older-versions). "Add router" in the portal shows the commands to run. To do it by hand, copy the package for the
architecture in `/etc/apk/arch` from the [releases](https://github.com/denysvitali/openwrt-mgmt/releases) to the router's `/tmp`, then:

```sh
apk add --allow-untrusted /tmp/openwrt-mgmt-agent-*.apk # not signed yet
```

The same command upgrades the agent and keeps its settings. From 0.2.0 on, agents do that themselves, unless turned off for the
site: the router downloads the version that fits the server from GitHub, and goes back if the new agent does not work. To use
a mirror, set `openwrt-mgmt.agent.releases` on the router to what replaces `https://github.com/.../releases/download`. The
small Tailscale comes from there as well.

The agent survives an upgrade of OpenWrt that keeps the settings, also from LuCI, if it is newer than 0.5.0 and about 2 MB of flash
are free. Otherwise, only the settings and the router's identity stay, so install it again. `apk` does not know the agent
afterwards, until its next update. To remove it before that, install it again first.

### When the flash is full

An update needs about 1.5 MB of free flash, and agents before 0.7.0 need 2.5 MB. Routers with 16 MB have that, unless other
packages take it. The portal says how much is missing. Removing packages helps, or turning off Tailscale until the update is done. If neither is
possible, the old program has to go first. The router works meanwhile, but without the agent if the power is cut. Then install the package again:

```sh
V=0.7.0; F=openwrt-mgmt-agent-$V-r1-$(cat /etc/apk/arch).apk; cd /tmp
U=https://github.com/denysvitali/openwrt-mgmt/releases/download/v$V
wget $U/$F $U/SHA256SUMS && grep " $F\$" SHA256SUMS | sha256sum -c || echo STOP
# Only if it says OK:
/etc/init.d/openwrt-mgmt stop
cp /etc/apk/world /tmp/world.old
cp -p /usr/sbin/openwrt-mgmt-agent /tmp/agent.old && cmp /usr/sbin/openwrt-mgmt-agent /tmp/agent.old && rm /usr/sbin/openwrt-mgmt-agent
apk add --allow-untrusted --no-network /tmp/$F
# If that fails, this is the way back:
cp /tmp/world.old /etc/apk/world; cp -p /tmp/agent.old /usr/sbin/openwrt-mgmt-agent; /etc/init.d/openwrt-mgmt start
```

### Older versions

On OpenWrt 23.05 and 24.10, and on what vendors such as GL.iNet build on these, the agent shows how the router is doing and updates
itself, but refuses every change. Those versions get no fixes anymore, and no config was ever tried on them. Their package ends in `.ipk`:

```sh
. /etc/openwrt_release && echo $DISTRIB_ARCH # which one to copy to /tmp
opkg install /tmp/openwrt-mgmt-agent-*.ipk
```

### Limits

To try this out, or if you do not want to trust the server with everything, set limits on the router. They are options of
`openwrt-mgmt.agent`, count at once, and nothing the server sends can change them:

```sh
uci set openwrt-mgmt.agent.only_monitor=1      # no config, no restart, no upgrade of OpenWrt
uci set openwrt-mgmt.agent.no_tailscale=1      # also leaves the tailnet if it joined through the portal
uci set openwrt-mgmt.agent.no_wifi_passwords=1 # they stay on the router when it is imported
uci commit openwrt-mgmt
```

The agent still updates itself, unless that is turned off for the site. The server still sees the config without passwords, and who is connected.

Within a release line, a router can also be upgraded from the portal, on its page under "System". It then asks OpenWrt's build
service for an image with its packages. If a disk
extends its flash (extroot), the router first runs from flash, then moves the new system to the disk and installs the other packages again.
What was on the disk stays there in `openwrt-mgmt-before-VERSION`, until the next upgrade. To use another one, set `openwrt-mgmt.agent.builds` on the router to its address.
