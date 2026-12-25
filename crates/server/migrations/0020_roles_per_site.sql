-- People who may only see some sites of an org. They are not in `member`, because the
-- server before this one would show them the whole org: it does not know them, so it
-- lets them see nothing.
CREATE TABLE site_member (
    account_id bigint NOT NULL REFERENCES account ON DELETE CASCADE,
    site_id bigint NOT NULL REFERENCES site ON DELETE CASCADE,
    role text NOT NULL CHECK (role IN ('viewer', 'editor')),
    PRIMARY KEY (account_id, site_id)
);
CREATE INDEX ON site_member (site_id);

-- The sites of an invitation with the role `sites`. The server before this one cannot
-- accept such an invitation, as `member` does not take that role.
ALTER TABLE invitation
    DROP CONSTRAINT invitation_role_check,
    ADD CONSTRAINT invitation_role_check CHECK (role IN ('viewer', 'editor', 'admin', 'sites'));
CREATE TABLE site_invitation (
    invitation_id bigint NOT NULL REFERENCES invitation ON DELETE CASCADE,
    site_id bigint NOT NULL REFERENCES site ON DELETE CASCADE,
    role text NOT NULL CHECK (role IN ('viewer', 'editor')),
    PRIMARY KEY (invitation_id, site_id)
);
CREATE INDEX ON site_invitation (site_id);

-- Nobody has both, whichever server lets them in. Otherwise, some access would be left
-- once someone takes away that to the whole org.
CREATE FUNCTION forget_site_member() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM site_member USING site
        WHERE site.id = site_id AND site.org_id = NEW.org_id AND account_id = NEW.account_id;
    RETURN NEW;
END $$;
CREATE TRIGGER forget_site_member AFTER INSERT ON member
    FOR EACH ROW EXECUTE FUNCTION forget_site_member();
