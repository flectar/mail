-- Verified BIMI brand logos learned from receiver-stamped BIMI-Indicator
-- (inline SVG Tiny-PS) and BIMI-Location (HTTPS SVG URL) headers on messages
-- whose receiving server vouches for BIMI authentication.
CREATE TABLE IF NOT EXISTS bimi_logos (
  domain TEXT PRIMARY KEY,
  svg TEXT,
  location TEXT,
  updated_at INTEGER NOT NULL
);
