CREATE TABLE org (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name text NOT NULL
);
INSERT INTO org (name) VALUES ('Default');

CREATE TABLE site (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    org_id bigint NOT NULL REFERENCES org,
    name text NOT NULL,
    UNIQUE (org_id, name),
    UNIQUE (org_id, id)
);

CREATE TABLE enrollment_token (
    sha256 bytea PRIMARY KEY,
    org_id bigint NOT NULL,
    site_id bigint NOT NULL,
    expires_at timestamptz NOT NULL,
    FOREIGN KEY (org_id, site_id) REFERENCES site (org_id, id) ON DELETE CASCADE
);

CREATE TABLE device (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    org_id bigint NOT NULL,
    site_id bigint NOT NULL,
    public_key bytea NOT NULL UNIQUE,
    approved boolean NOT NULL DEFAULT false,
    enrolled_at timestamptz NOT NULL DEFAULT now(),
    last_seen timestamptz NOT NULL DEFAULT now(),
    -- Reported by the router.
    hostname text NOT NULL DEFAULT '',
    model text NOT NULL DEFAULT '',
    openwrt_release text NOT NULL DEFAULT '',
    openwrt_target text NOT NULL DEFAULT '',
    agent_version text NOT NULL DEFAULT '',
    protocol_version bigint NOT NULL DEFAULT 0,
    applied_revision bigint NOT NULL DEFAULT 0,
    FOREIGN KEY (org_id, site_id) REFERENCES site (org_id, id)
);
