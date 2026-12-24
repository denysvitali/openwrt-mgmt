-- The version of OpenWrt that an admin told the router to install, and when. Empty
-- once it is back with it, or has said why it did not.
ALTER TABLE device
    ADD openwrt_sent text NOT NULL DEFAULT '',
    ADD openwrt_sent_at timestamptz;
