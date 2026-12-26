-- What a switch counts and measures, one row for each minute. The lists are by port.
CREATE TABLE switch_sample (
    switch_id bigint NOT NULL REFERENCES switch ON DELETE CASCADE,
    at timestamptz NOT NULL DEFAULT now(),
    -- Bytes from its point of view, and packets that arrived broken. They only go up, or
    -- start over.
    received double precision[] NOT NULL,
    sent double precision[] NOT NULL,
    errors double precision[] NOT NULL,
    -- In °C.
    temperature real,
    PRIMARY KEY (switch_id, at)
);
CREATE INDEX ON switch_sample USING brin (at);
