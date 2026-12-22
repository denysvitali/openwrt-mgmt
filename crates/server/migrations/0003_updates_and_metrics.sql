ALTER TABLE site ADD auto_update boolean NOT NULL DEFAULT true;

ALTER TABLE device
    -- An admin wants the update now.
    ADD update_requested boolean NOT NULL DEFAULT false,
    -- The last agent version the router was told to install, and when.
    ADD update_sent text NOT NULL DEFAULT '',
    ADD update_sent_at timestamptz,
    -- As the router reports it. The version is only set if it was installed and did not work.
    ADD update_failed text NOT NULL DEFAULT '',
    ADD update_error text NOT NULL DEFAULT '';

-- What a router measures, for example the bytes received on one interface.
CREATE TABLE series (
    id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    device_id bigint NOT NULL REFERENCES device ON DELETE CASCADE,
    name text NOT NULL,
    -- key=value, separated by line feeds.
    attributes text NOT NULL,
    -- A counter that only goes up, or starts over.
    counter boolean NOT NULL,
    last_used date NOT NULL DEFAULT current_date,
    UNIQUE (device_id, name, attributes)
);

-- One row per router and minute: a row per value would take ten times the space.
CREATE TABLE sample (
    device_id bigint NOT NULL REFERENCES device ON DELETE CASCADE,
    at timestamptz NOT NULL DEFAULT now(),
    series integer[] NOT NULL,
    value double precision[] NOT NULL,
    PRIMARY KEY (device_id, at)
);
CREATE INDEX ON sample USING brin (at);
