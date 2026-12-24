-- Settings that several sites share. Each of these sites also has them among its
-- own, so the server before this one keeps working with those.
CREATE TABLE blueprint (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    org_id bigint NOT NULL REFERENCES org ON DELETE CASCADE,
    name text NOT NULL,
    -- Encrypted openwrt_mgmt.settings.v1.SiteSettings, and a version as in site.
    settings bytea,
    settings_version bigint NOT NULL DEFAULT 0,
    UNIQUE (org_id, name),
    UNIQUE (org_id, id)
);

ALTER TABLE site
    ADD blueprint_id bigint,
    -- Encrypted openwrt_mgmt.settings.v1.BlueprintLinks.
    ADD blueprint_links bytea,
    ADD FOREIGN KEY (org_id, blueprint_id) REFERENCES blueprint (org_id, id);
