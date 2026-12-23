-- Encrypted openwrt_mgmt.settings.v1.DeviceSettings, as they can have passwords now.
-- Replaces `settings`, which still counts for devices that were not saved since.
ALTER TABLE device ADD sealed_settings bytea;
