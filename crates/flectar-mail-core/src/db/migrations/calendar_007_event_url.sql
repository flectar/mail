-- The event's web page, its URL property (RFC 5545 §3.8.4.6). A link there
-- is its meeting link only when it is on a meeting service.
ALTER TABLE calendar_events ADD COLUMN url TEXT;
