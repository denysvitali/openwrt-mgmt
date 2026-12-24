-- The version of the agent that sent the last report. One that has only
-- connected may still trip over what it finds on the router.
ALTER TABLE device
    ADD reported_version text NOT NULL DEFAULT '',
    -- Since the last config works, as far as the router can tell.
    ADD awaited_since timestamptz;
UPDATE device SET reported_version = agent_version;

-- Who was there right before a router got a new config. A router only notices
-- by itself if the server is gone, not if a config locks them out.
CREATE TABLE awaited_client (
    device_id bigint NOT NULL REFERENCES device ON DELETE CASCADE,
    mac text NOT NULL,
    -- Or else on a cable. Many of those sleep, so they are only a hint.
    wifi boolean NOT NULL,
    -- Seen since, by any router of the site.
    back boolean NOT NULL DEFAULT false,
    -- By this one. The others may still have the old config.
    here boolean NOT NULL DEFAULT false,
    PRIMARY KEY (device_id, mac)
);

-- What is still open about revisions that were created together. Older ones, and
-- those of the server before this one, have no row, and nothing is open.
CREATE TABLE rollout (
    id bigint PRIMARY KEY,
    org_id bigint NOT NULL REFERENCES org ON DELETE CASCADE,
    -- Since the first router has it.
    works_since timestamptz,
    -- The others wait until the clients of the first one are back, or an admin
    -- goes on without them.
    held boolean NOT NULL,
    -- It goes back after this time, unless an admin keeps it. NULL once that is
    -- decided.
    undo_minutes integer,
    undo_at timestamptz,
    -- Who decided that every router that has it goes back.
    undone_by text
);
