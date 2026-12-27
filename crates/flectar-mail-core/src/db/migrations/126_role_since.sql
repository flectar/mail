-- When a folder became what its role says, such as Junk, so that old mail in
-- a folder that is made Junk or Trash isn't deleted at once: it counts from
-- then. `noted_role` is the role at that time, '' for a folder that is new
-- here, as its mail is too. The folders here already have had their roles for
-- longer, and no time. Milliseconds since the epoch.
ALTER TABLE folders ADD COLUMN role_since INTEGER;
ALTER TABLE folders ADD COLUMN noted_role TEXT DEFAULT '';
UPDATE folders SET noted_role = role;
