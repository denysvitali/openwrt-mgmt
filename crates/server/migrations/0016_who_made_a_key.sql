-- Who made an API key, so that it can go with them. `created_by` is only for show, as
-- addresses change hands. NULL if they are gone, or for keys that the server before this one made.
ALTER TABLE api_key ADD account_id bigint REFERENCES account ON DELETE SET NULL;
UPDATE api_key SET account_id = account.id FROM account WHERE email = created_by;
