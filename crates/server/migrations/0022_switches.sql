-- Switches that a router reads, as they cannot connect to the server themselves.
CREATE TABLE switch (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    device_id bigint NOT NULL REFERENCES device ON DELETE CASCADE,
    address text NOT NULL,
    -- Encrypted.
    password bytea,
    -- Of the one that answered first. Empty until then.
    mac text NOT NULL DEFAULT '',
    read_at timestamptz,
    UNIQUE (device_id, address)
);

-- What its config was from then on, as the switch said it.
CREATE TABLE switch_config (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    switch_id bigint NOT NULL REFERENCES switch ON DELETE CASCADE,
    at timestamptz NOT NULL DEFAULT now(),
    files bytea NOT NULL
);
CREATE INDEX ON switch_config (switch_id, id DESC);
