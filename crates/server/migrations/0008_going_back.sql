-- What the router had itself of what this revision changed, to be able to go
-- back to it. Encrypted like the config. Missing for older revisions.
ALTER TABLE revision ADD replaced bytea;
