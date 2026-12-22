-- Encrypted openwrt_mgmt.settings.v1.SiteSettings. The version catches two admins editing at once.
ALTER TABLE site ADD settings bytea, ADD settings_version bigint NOT NULL DEFAULT 0;

ALTER TABLE device
    -- openwrt_mgmt.settings.v1.DeviceSettings
    ADD settings bytea NOT NULL DEFAULT '',
    -- The last openwrt_mgmt.agent.v1.Report, without what changes all the time.
    ADD inventory bytea,
    ADD failed_revision bigint NOT NULL DEFAULT 0,
    -- What it enrolled with. Rejecting the router revokes it.
    ADD enrollment_token bytea;

CREATE SEQUENCE rollout_id;

-- What was sent to a router, or is about to be. Also the history of its config.
CREATE TABLE revision (
    org_id bigint NOT NULL REFERENCES org,
    device_id bigint NOT NULL REFERENCES device ON DELETE CASCADE,
    number bigint NOT NULL,
    -- Revisions created together. The others wait until the first one works.
    rollout bigint NOT NULL,
    first boolean NOT NULL,
    state text NOT NULL DEFAULT 'queued'
        CHECK (state IN ('queued', 'sent', 'applied', 'failed', 'cancelled', 'superseded')),
    reason text NOT NULL DEFAULT '',
    overwrite boolean NOT NULL,
    -- Encrypted openwrt_mgmt.agent.v1.Apply.
    config bytea NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (device_id, number)
);
CREATE INDEX ON revision (rollout);
