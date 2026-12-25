# Read by sysupgrade, which keeps settings but no packages. Without this, the
# router would be lost to the server after an upgrade of OpenWrt.

# The new system has all of this on flash twice until its first boot is over, and may be
# larger. If that does not fit, OpenWrt loses the settings too.
openwrt_mgmt_fits() {
	local needed=$(($(wc -c <"$1") / 1024)) free settings
	if [ -n "$OPENWRT_MGMT_FREE" ]; then
		# Programs are on a disk, so nothing of this is on flash yet, and the agent has looked
		# how much room there is. Settings of programs that are not on flash count too.
		free=$OPENWRT_MGMT_FREE
		settings=$(sort -u "$2" | tr '\n' '\0' | xargs -0 du -k 2>/dev/null | awk '{ n += $1 } END { print n + 0 }')
		needed=$((2 * (needed + settings)))
	else
		free=$(df -k / | awk 'END { print $4 }')
	fi
	[ "$free" -ge $((needed + 1024)) ]
}

openwrt_mgmt_keep() {
	local kept=/tmp/openwrt-mgmt-kept.tgz ca="$(uci -q get openwrt-mgmt.agent.ca)"
	# One of the admin's own is a setting too. The other one is part of OpenWrt.
	[ "$ca" = /etc/ssl/certs/ca-certificates.crt ] || [ ! -f "$ca" ] || echo "$ca" >>"$1"
	# The rest is not for backups.
	[ -n "$IMAGE" ] || return 0
	# In memory on both sides of the upgrade. One archive, so that restore can tell
	# whether it is complete.
	if (
		set -o pipefail
		while read -r file; do
			# The settings are kept anyway.
			case "$file" in /etc/config/*) continue ;; esac
			[ ! -f "$file" ] || echo "${file#/}"
		done </lib/apk/packages/openwrt-mgmt-agent.list | tar c -C / -T - | gzip >$kept
	) && openwrt_mgmt_fits $kept "$1" && cp /usr/share/openwrt-mgmt/restore /etc/uci-defaults/00-openwrt-mgmt; then
		# Last, so that the settings come first if there is too little space. The links have to be
		# there when the router starts, as nobody looks for them again afterwards.
		{
			find /etc/rc.d -name 'S??openwrt-mgmt*'
			echo /etc/uci-defaults/00-openwrt-mgmt
			echo $kept
		} >>"$1"
	else
		echo "openwrt-mgmt: the agent will be gone after this upgrade" >&2
		rm -f $kept
		# Ends sysupgrade before it has changed anything, if the agent itself wants to upgrade.
		[ -z "$OPENWRT_MGMT_REQUIRED" ] || exit 1
	fi
	return 0
}

sysupgrade_init_conffiles="$sysupgrade_init_conffiles openwrt_mgmt_keep"
