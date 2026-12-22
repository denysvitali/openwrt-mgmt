-- An address that may join an org. It says nothing about an account that has or
-- had this address: only a login with it does.
CREATE TABLE invitation (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    org_id bigint NOT NULL REFERENCES org ON DELETE CASCADE,
    email text NOT NULL,
    role text NOT NULL CHECK (role IN ('viewer', 'editor', 'admin')),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (org_id, email)
);
CREATE INDEX ON invitation (email);

-- Until now, an invitation was an account that nobody had used.
INSERT INTO invitation (org_id, email, role)
    SELECT org_id, email, role FROM member JOIN account ON id = account_id WHERE google_id IS NULL;
DELETE FROM account WHERE google_id IS NULL;

ALTER TABLE account
    ALTER google_id SET NOT NULL,
    -- NULL once another Google account logged in with the address.
    ALTER email DROP NOT NULL;

-- They get bound to the password.
DELETE FROM session WHERE account_id IS NULL;
