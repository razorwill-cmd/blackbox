ALTER TABLE events ADD COLUMN http TEXT CHECK (http IS NULL OR json_valid(http));
