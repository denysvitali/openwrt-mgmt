-- Like sample, but only what is about single Wi-Fi clients. There can be many,
-- and the charts of a router should not have to read through them. Half the
-- precision is enough for these.
CREATE TABLE client_sample (
    device_id bigint NOT NULL REFERENCES device ON DELETE CASCADE,
    at timestamptz NOT NULL DEFAULT now(),
    series integer[] NOT NULL,
    value real[] NOT NULL,
    PRIMARY KEY (device_id, at)
);
CREATE INDEX ON client_sample USING brin (at);
