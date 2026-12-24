-- When the agents of a site may update by themselves, and changes that wait for
-- it start. All are NULL without one. Bit 0 of the days is Monday, `start` is in
-- minutes after midnight, and one that goes past midnight belongs to the day it
-- starts on.
ALTER TABLE site
    ADD window_days integer,
    ADD window_start integer,
    ADD window_minutes integer,
    ADD window_zone text;

-- When it has opened, or else opens next. The clock of the place only says when
-- it opens, and it lasts as long as ever: a time that is skipped in spring is an
-- hour later, and one that comes twice in autumn counts once. NULL if this
-- database does not know the time zone, so that one site cannot stop the others.
CREATE FUNCTION window_opens(days integer, start integer, minutes integer, zone text,
    moment timestamptz) RETURNS timestamptz LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN (SELECT min(opens) FROM generate_series(-1, 7) AS n
        CROSS JOIN LATERAL (SELECT (moment AT TIME ZONE zone)::date + n AS day) d
        CROSS JOIN LATERAL
            (SELECT (day + make_interval(mins => start)) AT TIME ZONE zone AS opens) o
        WHERE days >> (extract(isodow FROM day)::integer - 1) & 1 = 1
        AND opens + make_interval(mins => minutes) > moment);
EXCEPTION WHEN invalid_parameter_value THEN
    RETURN NULL;
END $$;

-- Planned ones become queued when it is time. The server before this one does
-- not know them and never sends any.
ALTER TABLE revision DROP CONSTRAINT revision_state_check;
ALTER TABLE revision ADD CONSTRAINT revision_state_check CHECK (state IN
    ('planned', 'queued', 'sent', 'applied', 'failed', 'cancelled', 'superseded'));
ALTER TABLE rollout
    ADD starts_at timestamptz,
    -- Each router only gets it while the window of its site is open.
    ADD in_window boolean NOT NULL DEFAULT false;

-- What is worth knowing for longer than the samples are kept. Days are in UTC.
CREATE TABLE daily (
    device_id bigint NOT NULL REFERENCES device ON DELETE CASCADE,
    day date NOT NULL,
    -- Bytes on the way to the internet.
    received double precision NOT NULL DEFAULT 0,
    sent double precision NOT NULL DEFAULT 0,
    -- For how many seconds it was approved, and away without the server being the cause.
    known_secs integer NOT NULL DEFAULT 0,
    away_secs integer NOT NULL DEFAULT 0,
    PRIMARY KEY (device_id, day)
);

ALTER TABLE enrollment_token
    ADD id bigint GENERATED ALWAYS AS IDENTITY UNIQUE,
    -- Empty for one that is made to add a router right now. Rejecting a router
    -- revokes that. The others are for many routers.
    ADD name text NOT NULL DEFAULT '',
    ADD created_by text NOT NULL DEFAULT '',
    ADD created_at timestamptz NOT NULL DEFAULT now(),
    -- How many may use it, NULL for any number, and how many did.
    ADD max_routers integer,
    ADD routers integer NOT NULL DEFAULT 0;

-- Routers that were removed, and cannot come back with the same token.
CREATE TABLE refused_key (
    token bytea NOT NULL REFERENCES enrollment_token ON DELETE CASCADE,
    public_key bytea NOT NULL,
    PRIMARY KEY (token, public_key)
);
