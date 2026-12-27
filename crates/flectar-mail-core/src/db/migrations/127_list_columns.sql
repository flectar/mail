-- How a mail list shows its mail: the columns of its table, as the app writes
-- them, or nothing for the list without columns. The row with an empty key is
-- for every list without a row of its own. Like the saved orders, a row goes
-- with the folder, label or account its list belongs to.
CREATE TABLE list_columns (
  list_key TEXT PRIMARY KEY NOT NULL,
  columns TEXT NOT NULL,
  account_id INTEGER REFERENCES accounts(id) ON DELETE CASCADE,
  folder_id INTEGER REFERENCES folders(id) ON DELETE CASCADE,
  label_id INTEGER REFERENCES labels(id) ON DELETE CASCADE
) WITHOUT ROWID;
