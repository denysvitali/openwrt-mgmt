-- Someone who may log in with Google. Adding an address to an org creates it,
-- so this is also the list of who is allowed.
CREATE TABLE account (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- In lower case.
    email text NOT NULL UNIQUE,
    -- Google's id of the account, from the first login. An address can get a new owner.
    google_id text UNIQUE,
    name text NOT NULL DEFAULT '',
    last_login timestamptz
);

CREATE TABLE member (
    org_id bigint NOT NULL REFERENCES org ON DELETE CASCADE,
    account_id bigint NOT NULL REFERENCES account ON DELETE CASCADE,
    role text NOT NULL CHECK (role IN ('viewer', 'editor', 'admin')),
    PRIMARY KEY (org_id, account_id)
);
CREATE INDEX ON member (account_id);

CREATE TABLE session (
    sha256 bytea PRIMARY KEY,
    -- NULL for the password login.
    account_id bigint REFERENCES account ON DELETE CASCADE,
    expires_at timestamptz NOT NULL
);

CREATE TABLE api_key (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    org_id bigint NOT NULL REFERENCES org ON DELETE CASCADE,
    sha256 bytea NOT NULL UNIQUE,
    name text NOT NULL,
    role text NOT NULL CHECK (role IN ('viewer', 'editor')),
    created_by text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz,
    last_used timestamptz
);
CREATE INDEX ON api_key (org_id);

-- Who applied it.
ALTER TABLE revision ADD author text NOT NULL DEFAULT '';
