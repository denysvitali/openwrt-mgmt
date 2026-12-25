#!/bin/sh
# Brings back the agent from before an update. `upgrade.rs` puts this next to the files of
# that version, and runs it if the new one does not work. The boot script does if the power
# was cut before that was clear. It needs neither the internet nor an agent that works, and
# starts over if it is interrupted.

root=${ROOT:-}
old=$root/usr/lib/openwrt-mgmt-old
list=lib/apk/packages/openwrt-mgmt-agent.list
cd "$old" || exit 1

# First, as this makes room: JFFS2 refuses even to rename a file if there is too little.
rm -f "$root/usr/sbin/openwrt-mgmt-agent" "$root"/usr/sbin/.apk.*
# What only the new version has. Settings stay.
[ ! -e "$root/$list" ] || while read -r file; do
	case "$file" in /etc/config/*) continue ;; esac
	[ -e "files$file" ] || grep -qxF "files$file" rom || rm -f "$root$file"
done <"$root/$list"

# Links to the old files need no space. Each takes the place of the new one at once.
# What came with OpenWrt is still there, `rom` has the names.
put_back() {
	{
		find "$1" -type f
		grep "^$1/" rom
	} | while read -r kept; do
		file=$root/${kept#*/}
		mkdir -p "${file%/*}"
		if [ ! -f "$kept" ]; then
			! cmp -s "$root/rom/${kept#*/}" "$file" || continue
			cp -p "$root/rom/${kept#*/}" "$file.mgmt-old" || exit 1
		elif [ "$kept" -ef "$file" ]; then
			# Back already. The other link may be from an interruption.
			rm -f "$file.mgmt-old"
			continue
		else
			ln -f "$kept" "$file.mgmt-old" || exit 1
		fi
		mv -f "$file.mgmt-old" "$file" || exit 1
	done
}
put_back files || exit 1
# What `apk` knows, unless it has installed something else since.
if [ ! -s after ] || [ "$(md5sum <"$root/lib/apk/db/installed")" = "$(cat after)" ]; then
	# If this is interrupted, the rest has to follow.
	rm -f after && put_back apk || exit 1
fi

cd /
sync
# Renamed first: with a part of it, nobody could go back.
rm -rf "$old.gone"
mv "$old" "$old.gone" && rm -rf "$old.gone"
sync
