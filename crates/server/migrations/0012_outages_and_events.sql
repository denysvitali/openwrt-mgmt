-- When the server was running. Between these, it does not know about any router.
CREATE TABLE server_run (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    started_at timestamptz NOT NULL DEFAULT now(),
    -- Updated every minute.
    alive_at timestamptz NOT NULL DEFAULT now()
);

-- When an approved router was away for more than a few minutes.
CREATE TABLE outage (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    org_id bigint NOT NULL REFERENCES org ON DELETE CASCADE,
    device_id bigint NOT NULL REFERENCES device ON DELETE CASCADE,
    started_at timestamptz NOT NULL,
    -- NULL while it lasts.
    ended_at timestamptz,
    -- Likely, from what the router says once it is back. Empty if unknown.
    cause text NOT NULL DEFAULT '' CHECK (cause IN ('', 'power', 'line', 'server'))
);
-- Those that last, at most one per router.
CREATE UNIQUE INDEX ON outage (device_id) WHERE ended_at IS NULL;
CREATE INDEX ON outage (device_id, started_at);

-- What happened, and who did it. Outlives what it is about, so there are no
-- foreign keys to it. Never has the values of settings.
CREATE TABLE event (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    org_id bigint NOT NULL REFERENCES org ON DELETE CASCADE,
    at timestamptz NOT NULL DEFAULT now(),
    -- An openwrt_mgmt.portal.v1.EventKind.
    kind text NOT NULL,
    -- Empty if nobody did it, such as a router that restarts.
    actor text NOT NULL,
    site_id bigint,
    device_id bigint,
    -- What the site or router was called.
    name text NOT NULL,
    detail text NOT NULL
);
CREATE INDEX ON event (org_id, id);
CREATE INDEX ON event (device_id, id);

-- The address it has towards the internet, to notice a new one.
ALTER TABLE device ADD uplink_address text NOT NULL DEFAULT '';
