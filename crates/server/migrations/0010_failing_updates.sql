-- Since when the agent cannot be updated. Unlike the error, it stays while the router tries again.
ALTER TABLE device ADD update_failing_since timestamptz;
