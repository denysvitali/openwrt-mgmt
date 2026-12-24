-- The port with the cable towards the internet, the highest speed it had lately in
-- Mbit/s, and when that was. A broken cable often still works, but slower.
ALTER TABLE device
    ADD uplink_port text NOT NULL DEFAULT '',
    ADD uplink_speed integer NOT NULL DEFAULT 0,
    ADD uplink_speed_at timestamptz;
