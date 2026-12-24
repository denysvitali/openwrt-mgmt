-- Where an org wants to hear about problems.
CREATE TABLE webhook (
    org_id bigint PRIMARY KEY REFERENCES org ON DELETE CASCADE,
    -- Encrypted openwrt_mgmt.settings.v1.Webhook.
    sealed bytea NOT NULL,
    -- NULL until the problems of that time are known, which nobody is told about.
    watched_since timestamptz,
    -- Since the last message that got through, and why.
    failures integer NOT NULL DEFAULT 0,
    problem text NOT NULL DEFAULT '',
    retry_at timestamptz NOT NULL DEFAULT now()
);

-- Problems of the routers of these orgs, and who knows of them. In here, so that
-- a restart of the server neither repeats nor loses a message.
CREATE TABLE alert (
    org_id bigint NOT NULL REFERENCES webhook ON DELETE CASCADE,
    device_id bigint NOT NULL REFERENCES device ON DELETE CASCADE,
    kind text NOT NULL,
    since timestamptz NOT NULL,
    -- NULL while it lasts.
    ended_at timestamptz,
    -- new: may still go away by itself. due: has to be told. quiet: was there
    -- before the webhook.
    state text NOT NULL CHECK (state IN ('new', 'due', 'told', 'quiet')),
    PRIMARY KEY (device_id, kind)
);
CREATE INDEX ON alert (org_id);

-- Another router took its place. It stays for its history, is not approved
-- anymore and cannot connect.
ALTER TABLE device
    ADD archived_at timestamptz,
    ADD replaced_by bigint REFERENCES device ON DELETE SET NULL;
