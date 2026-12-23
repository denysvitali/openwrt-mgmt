-- Whether the routers get the agent of the newest commit instead of the last release.
ALTER TABLE site ADD rolling_updates boolean NOT NULL DEFAULT false;
