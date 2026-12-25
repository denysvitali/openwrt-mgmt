-- When a router came to its site from another one, so that people who only see this site
-- do not get to know about the other. A trigger, because the server before this one moves
-- routers too.
ALTER TABLE device ADD came_at timestamptz;
UPDATE device SET came_at = (SELECT max(at) FROM event WHERE event.device_id = device.id
    AND kind IN ('EVENT_KIND_MOVED', 'EVENT_KIND_REPLACED'));
CREATE FUNCTION note_new_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.came_at = now();
    RETURN NEW;
END $$;
CREATE TRIGGER note_new_site BEFORE UPDATE OF site_id ON device
    FOR EACH ROW WHEN (OLD.site_id <> NEW.site_id) EXECUTE FUNCTION note_new_site();
