-- The mail store as its first 128 steps leave it, for a new store to start from.
-- Written by the test a_new_store_is_the_one_its_steps_make in migrations.rs.
CREATE TABLE folders (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  path TEXT NOT NULL,
  delimiter TEXT,
  role TEXT,
  uidvalidity INTEGER,
  uidnext INTEGER,
  highestmodseq INTEGER,
  last_seen_uid INTEGER NOT NULL DEFAULT 0,
  backfill_cursor INTEGER,
  backfill_done INTEGER NOT NULL DEFAULT 0,
  jmap_id TEXT, parent_id INTEGER REFERENCES folders(id) ON DELETE SET NULL, selectable INTEGER NOT NULL DEFAULT 1
  CHECK (selectable IN (0, 1)), can_create_children INTEGER NOT NULL DEFAULT 1
  CHECK (can_create_children IN (0, 1)), can_rename INTEGER NOT NULL DEFAULT 1
  CHECK (can_rename IN (0, 1)), can_delete INTEGER NOT NULL DEFAULT 1
  CHECK (can_delete IN (0, 1)), missing_on_server INTEGER NOT NULL DEFAULT 0
  CHECK (missing_on_server IN (0, 1)), server_messages INTEGER, server_unseen INTEGER, moved_to_at INTEGER, server_only_unseen INTEGER, detected_role TEXT, sync_refused TEXT, ews_id TEXT, ews_item_state TEXT, ews_listing INTEGER NOT NULL DEFAULT 0
  CHECK (ews_listing IN (0, 1)), ews_history_from INTEGER, can_add_mail INTEGER NOT NULL DEFAULT 1
    CHECK (can_add_mail IN (0, 1)), can_remove_mail INTEGER NOT NULL DEFAULT 1
    CHECK (can_remove_mail IN (0, 1)), can_mark_read INTEGER NOT NULL DEFAULT 1
    CHECK (can_mark_read IN (0, 1)), can_set_keywords INTEGER NOT NULL DEFAULT 1
    CHECK (can_set_keywords IN (0, 1)), role_since INTEGER, noted_role TEXT DEFAULT '',
  UNIQUE(account_id, path)
);
CREATE UNIQUE INDEX idx_folders_jmap_id
  ON folders(account_id, jmap_id) WHERE jmap_id IS NOT NULL;
CREATE TABLE threads (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  gm_thrid TEXT,
  jmap_id TEXT,
  subject_norm TEXT,
  last_message_at INTEGER NOT NULL DEFAULT 0,
  message_count INTEGER NOT NULL DEFAULT 0,
  unread_count INTEGER NOT NULL DEFAULT 0,
  starred_count INTEGER NOT NULL DEFAULT 0,
  attachment_count INTEGER NOT NULL DEFAULT 0,
  snippet TEXT NOT NULL DEFAULT '',
  participants_json TEXT NOT NULL DEFAULT '[]',
  routed_tab TEXT
, important_count INTEGER NOT NULL DEFAULT 0, pinned_tab TEXT, resurfaced_at INTEGER);
CREATE INDEX idx_threads_recent
  ON threads(account_id, last_message_at DESC, id DESC);
CREATE INDEX idx_threads_gm ON threads(account_id, gm_thrid);
CREATE INDEX idx_threads_last_msg ON threads(last_message_at DESC, id DESC);
CREATE INDEX idx_threads_routed_tab ON threads(routed_tab);
CREATE UNIQUE INDEX idx_threads_jmap_id
  ON threads(account_id, jmap_id) WHERE jmap_id IS NOT NULL;
CREATE TABLE messages (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  thread_id INTEGER REFERENCES threads(id),
  folder_id INTEGER REFERENCES folders(id),
  uid INTEGER,
  message_id TEXT,
  gm_msgid TEXT,
  gm_thrid TEXT,
  subject TEXT NOT NULL DEFAULT '',
  from_name TEXT,
  from_addr TEXT,
  sender_addr TEXT,
  to_json TEXT NOT NULL DEFAULT '[]',
  cc_json TEXT NOT NULL DEFAULT '[]',
  bcc_json TEXT NOT NULL DEFAULT '[]',
  date INTEGER NOT NULL,
  internal_date INTEGER,
  is_read INTEGER NOT NULL DEFAULT 0,
  is_starred INTEGER NOT NULL DEFAULT 0,
  is_draft INTEGER NOT NULL DEFAULT 0,
  is_outgoing INTEGER NOT NULL DEFAULT 0,
  is_automated INTEGER NOT NULL DEFAULT 0,
  has_attachments INTEGER NOT NULL DEFAULT 0,
  size INTEGER,
  snippet TEXT NOT NULL DEFAULT '',
  body_state TEXT NOT NULL DEFAULT 'none' CHECK (body_state IN ('none','fetching','cached')),
  raw_path TEXT,
  list_unsubscribe TEXT,
  list_unsubscribe_post TEXT,
  embedding_state TEXT NOT NULL DEFAULT 'none' CHECK (embedding_state IN ('none','pending','done')),
  mime_plan_json TEXT,
  local_subject_prefix TEXT NOT NULL DEFAULT '',
  local_body_note TEXT NOT NULL DEFAULT '',
  sender_verification TEXT NOT NULL DEFAULT ''
    CHECK (sender_verification IN ('', 'domain', 'microsoft', 'bimi', 'brand')),
  gmail_sync_generation INTEGER,
  gmail_draft_id TEXT,
  jmap_id TEXT,
  jmap_blob_id TEXT, contact_learning_recorded INTEGER NOT NULL DEFAULT 0
  CHECK (contact_learning_recorded IN (0, 1)), jmap_attachments_blob_id TEXT, relink_pending INTEGER NOT NULL DEFAULT 0
  CHECK (relink_pending IN (0, 1)), verification_code TEXT, list_id TEXT, receipt_to TEXT, receipt_confirm INTEGER NOT NULL DEFAULT 0, receipt_handled INTEGER NOT NULL DEFAULT 0, importance INTEGER NOT NULL DEFAULT 0, rules_waiting TEXT, folder_since INTEGER, ews_id TEXT, ews_unlisted INTEGER NOT NULL DEFAULT 0
  CHECK (ews_unlisted IN (0, 1)), reply_to TEXT, graph_draft_key TEXT, list_post TEXT,
  UNIQUE(account_id, folder_id, uid)
);
CREATE INDEX idx_messages_thread ON messages(thread_id, date);
CREATE INDEX idx_messages_msgid ON messages(account_id, message_id);
CREATE INDEX idx_messages_folder_uid ON messages(folder_id, uid);
CREATE INDEX idx_messages_gm_msgid ON messages(account_id, gm_msgid);
CREATE INDEX idx_messages_embedding_pending ON messages(date DESC)
  WHERE embedding_state = 'pending';
CREATE INDEX idx_messages_gmail_generation
  ON messages(account_id, gmail_sync_generation) WHERE gm_msgid IS NOT NULL;
CREATE INDEX idx_messages_gmail_draft
  ON messages(account_id, gmail_draft_id) WHERE gmail_draft_id IS NOT NULL;
CREATE UNIQUE INDEX idx_messages_jmap_id
  ON messages(account_id, jmap_id) WHERE jmap_id IS NOT NULL;
CREATE TABLE message_bodies (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  text_body TEXT,
  html_body TEXT
);
CREATE TABLE message_refs (
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  ref_message_id TEXT NOT NULL, position INTEGER,
  PRIMARY KEY (message_id, ref_message_id)
) WITHOUT ROWID;
CREATE INDEX idx_refs_lookup ON message_refs(ref_message_id);
CREATE TABLE attachments (
  id INTEGER PRIMARY KEY,
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  part_id TEXT,
  filename TEXT,
  mime_type TEXT,
  size INTEGER,
  content_id TEXT,
  is_inline INTEGER NOT NULL DEFAULT 0,
  file_path TEXT,
  imap_section TEXT,
  provider_attachment_id TEXT
, jmap_blob_id TEXT, parent_id INTEGER
  REFERENCES attachments(id) ON DELETE CASCADE, unpacked INTEGER, inside_message INTEGER NOT NULL DEFAULT 0);
CREATE INDEX idx_attachments_msg ON attachments(message_id);
CREATE UNIQUE INDEX idx_attachments_imap_section
  ON attachments(message_id, imap_section) WHERE imap_section IS NOT NULL;
CREATE UNIQUE INDEX idx_attachments_provider_id
  ON attachments(message_id, provider_attachment_id)
  WHERE provider_attachment_id IS NOT NULL;
CREATE TABLE contacts (
  id INTEGER PRIMARY KEY,
  email TEXT NOT NULL UNIQUE COLLATE NOCASE,
  name TEXT,
  send_count INTEGER NOT NULL DEFAULT 0,
  recv_count INTEGER NOT NULL DEFAULT 0,
  last_interacted INTEGER,
  folded TEXT);
CREATE INDEX idx_contacts_rank ON contacts(send_count DESC, last_interacted DESC);
CREATE TABLE contact_accounts (
  contact_id INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  send_count INTEGER NOT NULL DEFAULT 0,
  recv_count INTEGER NOT NULL DEFAULT 0,
  last_interacted INTEGER,
  PRIMARY KEY (contact_id, account_id)
) WITHOUT ROWID;
CREATE INDEX idx_contact_accounts_acct ON contact_accounts(account_id);
CREATE TABLE pending_actions (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  kind TEXT NOT NULL,
  message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
  thread_id INTEGER,
  payload TEXT NOT NULL DEFAULT '{}',
  state TEXT NOT NULL DEFAULT 'pending'
    CHECK (state IN ('pending','inflight','done','failed','cancelled')),
  attempts INTEGER NOT NULL DEFAULT 0,
  not_before INTEGER,
  created_at INTEGER NOT NULL,
  finished_at INTEGER,
  last_error TEXT
);
CREATE INDEX idx_actions_due
  ON pending_actions(account_id, state, not_before, created_at);
CREATE TABLE snoozes (
  thread_id INTEGER PRIMARY KEY REFERENCES threads(id) ON DELETE CASCADE,
  account_id INTEGER NOT NULL,
  wake_at INTEGER NOT NULL,
  orig_folder_id INTEGER
);
CREATE INDEX idx_snoozes_wake ON snoozes(wake_at);
CREATE TABLE snippets (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  shortcut TEXT UNIQUE,
  subject TEXT,
  body_text TEXT NOT NULL DEFAULT '',
  usage_count INTEGER NOT NULL DEFAULT 0
, sync_id TEXT
  CHECK (sync_id IS NULL OR (length(sync_id) = 32 AND sync_id NOT GLOB '*[^0-9a-f]*')));
CREATE TABLE route_cache (
  sender_domain TEXT PRIMARY KEY,
  route_key TEXT NOT NULL
);
CREATE TABLE drafts_meta (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  mode TEXT NOT NULL DEFAULT 'new',
  in_reply_to_message_id INTEGER,
  remote_uid INTEGER
, in_reply_to_header TEXT);
CREATE TABLE draft_attachments (
  id INTEGER PRIMARY KEY,
  draft_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  file_path TEXT NOT NULL,
  filename TEXT NOT NULL,
  mime_type TEXT
);
CREATE INDEX idx_draft_attachments ON draft_attachments(draft_id);
CREATE TABLE app_settings (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE message_embeddings (
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  chunk_index INTEGER NOT NULL,
  model_id TEXT NOT NULL,
  dim INTEGER NOT NULL,
  vec BLOB NOT NULL,
  PRIMARY KEY (message_id, chunk_index, model_id)
);
CREATE INDEX idx_embeddings_model ON message_embeddings(model_id);
CREATE TABLE ai_usage_events (
  id INTEGER PRIMARY KEY,
  occurred_at INTEGER NOT NULL,
  model TEXT NOT NULL,
  scenario TEXT NOT NULL,
  prompt_tokens INTEGER NOT NULL DEFAULT 0,
  completion_tokens INTEGER NOT NULL DEFAULT 0,
  total_tokens INTEGER NOT NULL DEFAULT 0,
  exact INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_ai_usage_occurred ON ai_usage_events(occurred_at);
CREATE TABLE sync_failures (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  stage TEXT NOT NULL CHECK (stage IN ('header','content')),
  folder_id INTEGER REFERENCES folders(id) ON DELETE CASCADE,
  message_id INTEGER REFERENCES messages(id) ON DELETE CASCADE,
  uid INTEGER,
  attempts INTEGER NOT NULL DEFAULT 1,
  next_retry_at INTEGER,
  last_error TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL, notify_min_uid INTEGER,
  CHECK (
    (stage = 'header' AND folder_id IS NOT NULL AND uid IS NOT NULL AND message_id IS NULL)
    OR
    (stage = 'content' AND folder_id IS NULL AND uid IS NULL AND message_id IS NOT NULL)
  )
);
CREATE UNIQUE INDEX idx_sync_failures_header
  ON sync_failures(folder_id, uid) WHERE stage = 'header';
CREATE UNIQUE INDEX idx_sync_failures_content
  ON sync_failures(message_id) WHERE stage = 'content';
CREATE INDEX idx_sync_failures_due
  ON sync_failures(account_id, stage, next_retry_at, updated_at);
CREATE TABLE gmail_sync_state (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  sync_cursor TEXT,
  history_id TEXT,
  history_page_token TEXT,
  generation INTEGER NOT NULL DEFAULT 0,
  full_started_at INTEGER,
  backfill_done INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL DEFAULT 0
, count_history_id TEXT);
CREATE TABLE jmap_sync_state (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  mailbox_state TEXT,
  email_state TEXT,
  identity_state TEXT,
  last_full_sync INTEGER
, full_sync_state TEXT, count_state TEXT);
CREATE TABLE message_folders (
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE, since INTEGER,
  PRIMARY KEY (message_id, folder_id)
);
CREATE INDEX idx_message_folders_folder ON message_folders(folder_id, message_id);
CREATE TABLE cross_store_operations (
  kind TEXT NOT NULL,
  account_id INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (kind, account_id),
  CHECK (kind IN ('remove_account'))
);
CREATE VIRTUAL TABLE messages_fts USING fts5(
  subject, from_text, to_text, body,
  content='',
  contentless_delete=1,
  tokenize="unicode61 remove_diacritics 2"
);
CREATE VIRTUAL TABLE attachment_files_fts USING fts5(
    filename, media_type, sender, subject,
    tokenize = 'unicode61 remove_diacritics 2', prefix = '2 3 4'
);
CREATE TRIGGER attachment_files_delete AFTER DELETE ON attachments BEGIN
    DELETE FROM attachment_files_fts WHERE rowid = old.id;
END;
CREATE VIRTUAL TABLE attachment_text_fts USING fts5(
 content, tokenize='unicode61 remove_diacritics 2',prefix='2 3 4'
);
CREATE TRIGGER attachment_text_delete AFTER DELETE ON attachments BEGIN
 DELETE FROM attachment_text_fts WHERE rowid=old.id;
END;
CREATE TRIGGER attachment_text_invalidate AFTER UPDATE OF jmap_blob_id,part_id,imap_section ON attachments BEGIN
 DELETE FROM attachment_text_fts WHERE rowid=old.id;
END;
CREATE TABLE carddav_addressbooks (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  url TEXT NOT NULL,
  display_name TEXT,
  ctag TEXT,
  sync_token TEXT,
  read_only INTEGER NOT NULL DEFAULT 0 CHECK (read_only IN (0, 1)),
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
  last_synced_at INTEGER, available INTEGER NOT NULL DEFAULT 1
  CHECK (available IN (0, 1)), graph_folder_id TEXT,
  UNIQUE(account_id, url)
);
CREATE UNIQUE INDEX idx_carddav_one_default
  ON carddav_addressbooks(account_id) WHERE is_default = 1;
CREATE INDEX idx_messages_thread_folder_account
    ON messages(thread_id, folder_id, account_id);
CREATE INDEX idx_messages_body_fetching
    ON messages(id)
    WHERE body_state = 'fetching';
CREATE INDEX idx_threads_unread
    ON threads(account_id, starred_count)
    WHERE unread_count > 0;
CREATE INDEX idx_contacts_unfolded ON contacts(id) WHERE folded IS NULL;
CREATE TABLE "labels" (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  color TEXT NOT NULL DEFAULT '#6b7280',
  keyword TEXT NOT NULL,
  position INTEGER NOT NULL DEFAULT 0,
  is_auto INTEGER NOT NULL DEFAULT 0,
  scope TEXT NOT NULL DEFAULT 'global'
    CHECK (scope IN ('account', 'global', 'automatic')),
  owner_account_id INTEGER REFERENCES accounts(id) ON DELETE CASCADE,
  origin TEXT NOT NULL DEFAULT 'user'
    CHECK (origin IN ('provider', 'user', 'system')),
  CHECK (
    (scope = 'account' AND owner_account_id IS NOT NULL AND is_auto = 0)
    OR (scope = 'global' AND owner_account_id IS NULL AND is_auto = 0)
    OR (scope = 'automatic' AND owner_account_id IS NULL AND is_auto = 1)
  )
);
CREATE TABLE "message_labels" (
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  label_id INTEGER NOT NULL REFERENCES "labels"(id) ON DELETE CASCADE,
  PRIMARY KEY (message_id, label_id)
);
CREATE TABLE "gmail_labels" (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  provider_id TEXT NOT NULL,
  name TEXT NOT NULL,
  kind TEXT NOT NULL DEFAULT 'system',
  folder_id INTEGER REFERENCES folders(id) ON DELETE SET NULL,
  local_label_id INTEGER REFERENCES "labels"(id) ON DELETE SET NULL,
  background_color TEXT,
  text_color TEXT, list_visibility TEXT,
  PRIMARY KEY (account_id, provider_id)
);
CREATE INDEX idx_labels_owner ON labels(owner_account_id, position, name);
CREATE INDEX idx_message_labels_label ON message_labels(label_id, message_id);
CREATE INDEX idx_gmail_labels_local ON gmail_labels(local_label_id, account_id);
CREATE TABLE sender_identities (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  email TEXT NOT NULL COLLATE NOCASE,
  display_name TEXT,
  reply_to_email TEXT,
  is_primary INTEGER NOT NULL DEFAULT 0 CHECK (is_primary IN (0, 1)),
  is_provider_default INTEGER NOT NULL DEFAULT 0
    CHECK (is_provider_default IN (0, 1)),
  verification_status TEXT NOT NULL DEFAULT 'accepted'
    CHECK (verification_status IN ('accepted', 'pending')),
  last_synced_at INTEGER NOT NULL DEFAULT 0, source TEXT NOT NULL DEFAULT 'provider'
  CHECK (source IN ('provider', 'manual')), delivery_status TEXT NOT NULL DEFAULT 'unknown'
  CHECK (delivery_status IN ('unknown', 'confirmed', 'rejected')), delivery_error TEXT, bcc TEXT NOT NULL DEFAULT '[]',
  PRIMARY KEY (account_id, email)
) WITHOUT ROWID;
CREATE INDEX idx_sender_identities_default
  ON sender_identities(account_id, is_provider_default DESC, is_primary DESC);
CREATE TABLE contact_learning_state (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  outgoing_since INTEGER NOT NULL,
  incoming_since INTEGER NOT NULL
);
CREATE INDEX idx_folders_parent ON folders(account_id, parent_id);
CREATE INDEX idx_messages_pending_body_page
  ON messages(folder_id, date DESC, id DESC)
  WHERE uid IS NOT NULL AND body_state = 'none';
CREATE TABLE contact_entries (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  document TEXT NOT NULL,
  revision INTEGER NOT NULL DEFAULT 1,
  is_favorite INTEGER NOT NULL DEFAULT 0 CHECK (is_favorite IN (0, 1)),
  -- Set when the entry's address book was removed before its local changes
  -- were uploaded.
  detached_unsynced INTEGER NOT NULL DEFAULT 0 CHECK (detached_unsynced IN (0, 1)),
  -- Links a contact kept after its address book was removed to the same card
  -- when the address book is connected again.
  uid TEXT,
  name TEXT NOT NULL,
  email TEXT NOT NULL,
  phone TEXT NOT NULL,
  company TEXT NOT NULL,
  job_title TEXT NOT NULL,
  website TEXT NOT NULL,
  birthday TEXT NOT NULL,
  postal_address TEXT NOT NULL,
  notes TEXT NOT NULL,
  tags TEXT NOT NULL,
  folded TEXT NOT NULL,
  photo_hash TEXT
, detached_from TEXT, detached_revision INTEGER);
CREATE TABLE contact_values (
  contact_id INTEGER NOT NULL REFERENCES contact_entries(id) ON DELETE CASCADE,
  line INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('EMAIL', 'TEL')),
  value TEXT NOT NULL,
  label TEXT NOT NULL,
  preference INTEGER NOT NULL,
  PRIMARY KEY (contact_id, line)
) WITHOUT ROWID;
CREATE INDEX idx_contact_values_value ON contact_values(kind, value COLLATE NOCASE);
CREATE INDEX idx_contact_entries_uid ON contact_entries(uid);
CREATE TABLE contact_photos (
  hash TEXT PRIMARY KEY,
  bytes BLOB NOT NULL
) WITHOUT ROWID;
CREATE INDEX idx_contact_entries_photo ON contact_entries(photo_hash)
  WHERE photo_hash IS NOT NULL;
CREATE TRIGGER contact_photo_released_by_delete AFTER DELETE ON contact_entries
WHEN OLD.photo_hash IS NOT NULL
BEGIN
  DELETE FROM contact_photos WHERE hash = OLD.photo_hash
    AND NOT EXISTS (SELECT 1 FROM contact_entries WHERE photo_hash = OLD.photo_hash);
END;
CREATE TRIGGER contact_photo_released_by_update AFTER UPDATE OF photo_hash ON contact_entries
WHEN OLD.photo_hash IS NOT NULL AND OLD.photo_hash IS NOT NEW.photo_hash
BEGIN
  DELETE FROM contact_photos WHERE hash = OLD.photo_hash
    AND NOT EXISTS (SELECT 1 FROM contact_entries WHERE photo_hash = OLD.photo_hash);
END;
CREATE TABLE carddav_objects (
  id INTEGER PRIMARY KEY,
  addressbook_id INTEGER NOT NULL REFERENCES carddav_addressbooks(id) ON DELETE CASCADE,
  entry_id INTEGER UNIQUE REFERENCES contact_entries(id) ON DELETE CASCADE,
  href TEXT NOT NULL,
  etag TEXT,
  remote_exists INTEGER NOT NULL DEFAULT 1 CHECK (remote_exists IN (0, 1)),
  dirty INTEGER NOT NULL DEFAULT 0 CHECK (dirty IN (0, 1)),
  deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1)),
  -- Counts local changes. An upload acknowledgement clears `dirty` only when
  -- no change was made after the uploaded revision.
  revision INTEGER NOT NULL DEFAULT 0,
  -- The server's version while it conflicts with a pending local change.
  conflict_vcard TEXT,
  conflict_etag TEXT,
  conflict_deleted INTEGER NOT NULL DEFAULT 0 CHECK (conflict_deleted IN (0, 1)),
  last_error TEXT, graph_create_id TEXT, graph_create_revision INTEGER, graph_refused TEXT, graph_name_changes INTEGER NOT NULL DEFAULT 0,
  UNIQUE (addressbook_id, href)
);
CREATE INDEX idx_carddav_objects_dirty ON carddav_objects(addressbook_id) WHERE dirty = 1;
CREATE TRIGGER contact_entries_detached BEFORE DELETE ON carddav_addressbooks
BEGIN
  DELETE FROM contact_entries WHERE id IN (
    SELECT entry_id FROM carddav_objects WHERE addressbook_id = OLD.id AND deleted = 1
  );
  UPDATE contact_entries SET detached_unsynced = 1 WHERE id IN (
    SELECT entry_id FROM carddav_objects
    WHERE addressbook_id = OLD.id
      AND (dirty = 1 OR conflict_vcard IS NOT NULL OR conflict_deleted = 1)
  );
END;
CREATE TABLE pop3_uidls (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  uidl TEXT NOT NULL CHECK (length(uidl) BETWEEN 1 AND 70),
  -- 'stored': downloaded; message_id empties once the message is deleted
  -- here. 'matched': the account already had the message, such as the Sent
  -- copy of mail sent to oneself, so the server's copy wasn't kept.
  -- 'skipped': older than the account's mail history when it was listed.
  -- 'failed': retried from retry_at, never when that is NULL.
  state TEXT NOT NULL CHECK (state IN ('stored', 'matched', 'skipped', 'failed')),
  message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
  size INTEGER NOT NULL CHECK (size >= 0),
  -- The message's Date, once known from its headers.
  sent_at INTEGER,
  stored_at INTEGER,
  -- When a complete listing first lacked this message. The row is kept for
  -- a while in case the server lists it again.
  missing_since INTEGER,
  attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
  retry_at INTEGER,
  last_error TEXT, retrieved_in INTEGER,
  PRIMARY KEY (account_id, uidl),
  CHECK (state NOT IN ('stored', 'matched') OR stored_at IS NOT NULL)
) WITHOUT ROWID;
CREATE INDEX pop3_uidls_message ON pop3_uidls(message_id)
  WHERE message_id IS NOT NULL;
CREATE TABLE pop3_sync_state (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  -- When the first complete download finished. Mail found after that is new
  -- mail and may notify.
  first_synced_at INTEGER,
  -- The last accepted sign-in and the server's minimum time between
  -- sign-ins (RFC 2449 LOGIN-DELAY).
  signed_in_at INTEGER,
  login_delay_secs INTEGER CHECK (login_delay_secs >= 0),
  -- How long the server keeps retrieved mail (RFC 2449 EXPIRE): NULL when it
  -- doesn't say, 'never', or a number of days.
  expire TEXT CHECK (
    expire IS NULL OR expire = 'never'
    OR (length(expire) BETWEEN 1 AND 10 AND expire NOT GLOB '*[^0-9]*')
  )
);
CREATE INDEX idx_messages_jmap_attachments_pending
  ON messages(account_id, date DESC, id DESC)
  WHERE has_attachments = 1 AND body_state <> 'cached' AND jmap_blob_id IS NOT NULL
    AND jmap_attachments_blob_id IS NOT jmap_blob_id;
CREATE TABLE jmap_full_sync_stored (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  email_id TEXT NOT NULL,
  PRIMARY KEY (account_id, email_id)
) WITHOUT ROWID;
CREATE INDEX idx_messages_relink_pending ON messages(account_id)
  WHERE relink_pending = 1;
CREATE INDEX idx_messages_account_recent
    ON messages(account_id, date DESC, id DESC);
CREATE INDEX idx_messages_recent
    ON messages(date DESC, id DESC);
CREATE INDEX idx_messages_unread
    ON messages(account_id, folder_id, thread_id, is_starred)
    WHERE is_read = 0 AND is_draft = 0;
CREATE TABLE mail_transfers (
  id INTEGER PRIMARY KEY,
  source_message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
  source_account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  target_folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
  is_move INTEGER NOT NULL,
  stage TEXT NOT NULL CHECK (stage IN ('fetch', 'upload', 'remove')),
  staged_path TEXT,
  -- What the source was when the transfer started, for the copy.
  rfc_message_id TEXT,
  seen INTEGER NOT NULL,
  flagged INTEGER NOT NULL,
  received_at INTEGER,
  attempts INTEGER NOT NULL DEFAULT 0,
  next_attempt_at INTEGER NOT NULL DEFAULT 0,
  error TEXT,
  created_at INTEGER NOT NULL
);
CREATE INDEX idx_mail_transfers_due ON mail_transfers(next_attempt_at);
CREATE TABLE "notification_outbox" (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL,
  message_id INTEGER UNIQUE REFERENCES messages(id) ON DELETE SET NULL,
  notified_message_id INTEGER NOT NULL,
  thread_id INTEGER REFERENCES threads(id) ON DELETE SET NULL,
  sender_name TEXT,
  sender_addr TEXT,
  subject TEXT NOT NULL DEFAULT '',
  -- Mail from a person rather than a robot: only that plays a sound.
  audible INTEGER NOT NULL DEFAULT 0 CHECK (audible IN (0, 1)),
  state TEXT NOT NULL DEFAULT 'pending'
    CHECK (state IN ('pending','delivering','delivered','suppressed','withdrawn')),
  -- Shown as part of its account's "new messages" summary rather than on its
  -- own.
  in_summary INTEGER NOT NULL DEFAULT 0 CHECK (in_summary IN (0, 1)),
  attempts INTEGER NOT NULL DEFAULT 0,
  not_before INTEGER,
  created_at INTEGER NOT NULL,
  claimed_at INTEGER,
  delivered_at INTEGER,
  suppressed_at INTEGER,
  suppression_reason TEXT,
  withdrawn_at INTEGER,
  last_error TEXT
, preview_deadline INTEGER);
CREATE INDEX idx_notification_outbox_due
  ON notification_outbox(state, not_before, created_at);
CREATE INDEX idx_messages_list ON messages(account_id, list_id) WHERE list_id IS NOT NULL;
CREATE TABLE blocked_senders (
  -- Lowercase, as compared with LOWER(messages.from_addr).
  address TEXT PRIMARY KEY NOT NULL,
  blocked_at INTEGER NOT NULL
);
CREATE TABLE returned_receipts (
  original_message_id TEXT NOT NULL,
  recipient TEXT NOT NULL COLLATE NOCASE,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  recipient_name TEXT,
  disposition TEXT NOT NULL
    CHECK (disposition IN ('displayed', 'deleted', 'dispatched', 'processed')),
  reported_at INTEGER NOT NULL,
  PRIMARY KEY (original_message_id, recipient, account_id)
) WITHOUT ROWID;
CREATE TABLE oldest_first_lists (
  list_key TEXT PRIMARY KEY NOT NULL,
  account_id INTEGER REFERENCES accounts(id) ON DELETE CASCADE,
  folder_id INTEGER REFERENCES folders(id) ON DELETE CASCADE,
  label_id INTEGER REFERENCES labels(id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE TABLE link_services (
    id INTEGER PRIMARY KEY,
    server_url TEXT NOT NULL,
    login_name TEXT NOT NULL,
    display_name TEXT NOT NULL,
    created_at INTEGER NOT NULL
, kind TEXT NOT NULL DEFAULT 'nextcloud', account_id INTEGER REFERENCES accounts(id) ON DELETE CASCADE);
CREATE TABLE agent_activity (
  id INTEGER PRIMARY KEY,
  occurred_at INTEGER NOT NULL,
  -- The name the agent's app gave itself.
  agent TEXT NOT NULL,
  tool TEXT NOT NULL,
  account_id INTEGER REFERENCES accounts(id) ON DELETE SET NULL,
  folder_id INTEGER REFERENCES folders(id) ON DELETE SET NULL,
  items INTEGER NOT NULL DEFAULT 0,
  -- 'done', 'refused' (outside the agent's access) or 'failed'.
  outcome TEXT NOT NULL
, undone_at INTEGER);
CREATE INDEX idx_agent_activity_occurred ON agent_activity(occurred_at);
CREATE TABLE agent_drafts (
  draft_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  -- The name the agent's app gave itself.
  agent TEXT NOT NULL,
  saved_at INTEGER NOT NULL
);
CREATE TABLE agent_activity_actions (
  activity_id INTEGER NOT NULL REFERENCES agent_activity(id) ON DELETE CASCADE,
  action_id INTEGER NOT NULL REFERENCES pending_actions(id) ON DELETE CASCADE,
  PRIMARY KEY (activity_id, action_id)
);
CREATE INDEX idx_agent_activity_actions_action ON agent_activity_actions(action_id);
CREATE TABLE agent_activity_labels (
  activity_id INTEGER NOT NULL REFERENCES agent_activity(id) ON DELETE CASCADE,
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  label_id INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
  -- 1 when the agent added the label, 0 when it removed it.
  added INTEGER NOT NULL,
  PRIMARY KEY (activity_id, message_id, label_id)
);
CREATE INDEX idx_agent_activity_labels_message ON agent_activity_labels(message_id);
CREATE INDEX idx_agent_activity_labels_label ON agent_activity_labels(label_id);
CREATE UNIQUE INDEX link_services_account ON link_services(account_id)
    WHERE account_id IS NOT NULL;
CREATE TABLE auto_replies (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  enabled INTEGER NOT NULL,
  subject TEXT NOT NULL,
  text TEXT NOT NULL,
  starts_at INTEGER,
  ends_at INTEGER,
  contacts_only INTEGER NOT NULL,
  domain_only INTEGER NOT NULL,
  -- When the app last saved them. It then uses the provider's permission to
  -- change mail settings, which a new sign-in asks for again.
  saved_at INTEGER,
  read_at INTEGER NOT NULL
);
CREATE TABLE mail_rules (
  id INTEGER PRIMARY KEY,
  -- The account whose mail a rule sorts, or NULL for every account's.
  account_id INTEGER REFERENCES accounts(id) ON DELETE CASCADE,
  position INTEGER NOT NULL,
  name TEXT NOT NULL,
  enabled INTEGER NOT NULL,
  match_all INTEGER NOT NULL,
  -- RuleCondition and RuleAction lists, as JSON.
  conditions_json TEXT NOT NULL,
  actions_json TEXT NOT NULL,
  stop INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX idx_mail_rules_position ON mail_rules(position, id);
CREATE INDEX idx_messages_rules_waiting ON messages(account_id)
  WHERE rules_waiting IS NOT NULL;
CREATE TABLE server_rules (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  written TEXT,
  -- ServerRulesState, as JSON.
  state_json TEXT NOT NULL,
  -- The ids of the rules the server runs, and RuleHere for the others, as
  -- JSON.
  on_server_json TEXT NOT NULL,
  here_json TEXT NOT NULL,
  checked_at INTEGER NOT NULL
);
CREATE TRIGGER messages_folder_since_insert AFTER INSERT ON messages
WHEN NEW.folder_since IS NULL
BEGIN
  UPDATE messages SET folder_since = CAST(strftime('%s', 'now') AS INTEGER) * 1000
  WHERE id = NEW.id;
END;
CREATE TRIGGER messages_folder_since_move AFTER UPDATE OF folder_id ON messages
WHEN NEW.folder_id IS NOT OLD.folder_id
BEGIN
  UPDATE messages SET folder_since = CAST(strftime('%s', 'now') AS INTEGER) * 1000
  WHERE id = NEW.id;
END;
CREATE TRIGGER message_folders_since_insert AFTER INSERT ON message_folders
WHEN NEW.since IS NULL
BEGIN
  UPDATE message_folders SET since = CAST(strftime('%s', 'now') AS INTEGER) * 1000
  WHERE message_id = NEW.message_id AND folder_id = NEW.folder_id;
END;
CREATE TABLE message_translations (
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  target TEXT NOT NULL,
  service TEXT NOT NULL,
  -- The language the service found the message in, when it said.
  source TEXT,
  html TEXT,
  text TEXT,
  -- Milliseconds since the epoch.
  created_at INTEGER NOT NULL,
  PRIMARY KEY (message_id, target, service)
) WITHOUT ROWID;
CREATE INDEX idx_message_translations_created ON message_translations(created_at);
CREATE TABLE device_sync (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  server_url TEXT NOT NULL,
  -- The group's signed membership chain, as this device verified it (JSON).
  chain TEXT NOT NULL,
  -- Server changes up to this sequence number are applied.
  cursor INTEGER NOT NULL DEFAULT 0 CHECK (cursor >= 0),
  -- The highest sequence number the server is known to have reached.
  seen INTEGER NOT NULL DEFAULT 0 CHECK (seen >= 0),
  -- The latest clock stamp, so stamps keep increasing across restarts.
  clock_ms INTEGER NOT NULL DEFAULT 0,
  clock_counter INTEGER NOT NULL DEFAULT 0,
  -- A device that just joined reads the group before it uploads anything,
  -- so it takes the group's preferences instead of overwriting them.
  adopting INTEGER NOT NULL DEFAULT 0 CHECK (adopting IN (0, 1)),
  created_at INTEGER NOT NULL,
  last_synced_at INTEGER,
  last_error TEXT
, turned_away TEXT
  CHECK (turned_away IS NULL OR turned_away IN ('removed', 'deleted')));
CREATE TABLE device_sync_outbox (
  record_id BLOB PRIMARY KEY CHECK (length(record_id) = 16),
  base_seq INTEGER NOT NULL CHECK (base_seq >= 0),
  stamp_ms INTEGER NOT NULL,
  stamp_counter INTEGER NOT NULL,
  stamp_device BLOB NOT NULL CHECK (length(stamp_device) = 16),
  collection TEXT NOT NULL,
  schema INTEGER NOT NULL,
  -- JSON; NULL deletes the record.
  body TEXT
) WITHOUT ROWID;
CREATE TABLE device_sync_local (
  record_id BLOB PRIMARY KEY CHECK (length(record_id) = 16),
  hash BLOB NOT NULL CHECK (length(hash) = 32)
) WITHOUT ROWID;
CREATE UNIQUE INDEX idx_snippets_sync_id ON snippets(sync_id) WHERE sync_id IS NOT NULL;
CREATE TRIGGER snippets_sync_id
AFTER INSERT ON snippets
WHEN NEW.sync_id IS NULL
BEGIN
  UPDATE snippets SET sync_id = lower(hex(randomblob(16))) WHERE id = NEW.id;
END;
CREATE TABLE synced_snoozes (
  sync_id TEXT PRIMARY KEY
    CHECK (length(sync_id) = 32 AND sync_id NOT GLOB '*[^0-9a-f]*'),
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  anchor TEXT NOT NULL,
  wake_at INTEGER NOT NULL,
  -- The conversation here, once its mail has arrived.
  thread_id INTEGER REFERENCES threads(id) ON DELETE SET NULL
);
CREATE INDEX idx_synced_snoozes_thread ON synced_snoozes(thread_id);
CREATE TABLE synced_sends (
  sync_id TEXT PRIMARY KEY
    CHECK (length(sync_id) = 32 AND sync_id NOT GLOB '*[^0-9a-f]*'),
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  -- The draft's Message-ID, without angle brackets.
  message_id TEXT NOT NULL,
  send_at INTEGER NOT NULL,
  -- The device that scheduled it, by device id in hex.
  origin TEXT NOT NULL,
  -- The draft's version on the mail server, once the device that
  -- scheduled it uploaded it: other devices send only that version.
  draft_ref TEXT,
  state TEXT NOT NULL DEFAULT 'scheduled'
    CHECK (state IN ('scheduled', 'sent', 'cancelled', 'failed')),
  -- Why the device that tried could not send it.
  error TEXT,
  -- The device that may send it, and until when its claim holds.
  claimed_by TEXT,
  claim_until INTEGER,
  -- The send this device queued for it, once it holds or makes one.
  action_id INTEGER REFERENCES pending_actions(id) ON DELETE SET NULL,
  -- Until when this device may send it: the end of its claim once the
  -- server took the claim. Never synced.
  may_send_until INTEGER,
  updated_at INTEGER NOT NULL
, mime BLOB, shadow_id INTEGER REFERENCES messages(id) ON DELETE SET NULL, file TEXT, preview BLOB, failed_here TEXT, sending TEXT);
CREATE INDEX idx_synced_sends_message ON synced_sends(account_id, message_id);
CREATE INDEX idx_synced_sends_action ON synced_sends(action_id);
CREATE TABLE reply_reminders (
  sync_id TEXT PRIMARY KEY
    CHECK (length(sync_id) = 32 AND sync_id NOT GLOB '*[^0-9a-f]*'),
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  -- The sent message's Message-ID, as messages.message_id holds it.
  message_id TEXT NOT NULL,
  remind_at INTEGER NOT NULL,
  -- When the time came here without a reply: the conversation shows at the
  -- top of the inbox until a reply arrives or the user dismisses it.
  due_at INTEGER,
  -- The conversation here, once the message has arrived.
  thread_id INTEGER REFERENCES threads(id) ON DELETE SET NULL
);
CREATE INDEX idx_reply_reminders_thread ON reply_reminders(thread_id);
CREATE UNIQUE INDEX idx_reply_reminders_message ON reply_reminders(account_id, message_id);
CREATE TABLE synced_send_files_gone (
  file TEXT PRIMARY KEY,
  -- The device that stored it, by device id in hex: only it removes it.
  origin TEXT NOT NULL
);
CREATE TRIGGER synced_send_file_replaced
AFTER UPDATE OF file ON synced_sends
WHEN OLD.file IS NOT NULL
  AND json_extract(OLD.file, '$.id') IS NOT json_extract(NEW.file, '$.id')
BEGIN
  INSERT OR IGNORE INTO synced_send_files_gone (file, origin)
  VALUES (OLD.file, OLD.origin);
END;
CREATE TRIGGER synced_send_file_forgotten
AFTER DELETE ON synced_sends
WHEN OLD.file IS NOT NULL
BEGIN
  INSERT OR IGNORE INTO synced_send_files_gone (file, origin)
  VALUES (OLD.file, OLD.origin);
END;
CREATE TABLE sign_in_shares (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK (kind IN ('password', 'oauth')),
  family TEXT NOT NULL,
  -- The record that carries it, named from the account, kind and family.
  record_id BLOB CHECK (length(record_id) = 16),
  -- The secret sealed for the group, as JSON {"epoch", "data"}; NULL while
  -- there is nothing to share.
  sealed TEXT,
  -- A keyed digest of the secret, to see a change without keeping it.
  fingerprint BLOB,
  -- A sign-in made on this device that should replace the shared one.
  fresh INTEGER NOT NULL DEFAULT 0 CHECK (fresh IN (0, 1)),
  -- The shared sign-in no longer works here: the record says so, and a
  -- device with a working one shares it instead.
  stale INTEGER NOT NULL DEFAULT 0 CHECK (stale IN (0, 1)),
  -- When the credential store was last read for it.
  checked_at INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (account_id, kind, family)
) STRICT;
CREATE TABLE sign_in_arrivals (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK (kind IN ('password', 'oauth')),
  family TEXT NOT NULL,
  record_id BLOB NOT NULL CHECK (length(record_id) = 16),
  sealed TEXT NOT NULL,
  PRIMARY KEY (account_id, kind, family)
) STRICT;
CREATE INDEX idx_pending_actions_message ON pending_actions(message_id);
CREATE INDEX idx_synced_sends_shadow ON synced_sends(shadow_id);
CREATE INDEX idx_messages_jmap_pending_body
  ON messages(account_id, date DESC, id DESC)
  WHERE jmap_blob_id IS NOT NULL AND body_state = 'none';
CREATE TABLE bodies_to_read_again (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE
);
CREATE TABLE app_key_shares (
  provider TEXT NOT NULL CHECK (provider IN ('gmail', 'microsoft')),
  -- The kind of device the keys are for, as for sign-ins.
  family TEXT NOT NULL,
  -- The record that carries them, named from the provider and family.
  record_id BLOB CHECK (length(record_id) = 16),
  -- The keys as the group has them, sealed, as JSON {"epoch", "data"};
  -- NULL while this device has none to share.
  sealed TEXT,
  -- A keyed digest of the keys this device last shared or took on.
  fingerprint BLOB,
  -- Keys saved on this device that should replace the group's.
  fresh INTEGER NOT NULL DEFAULT 0 CHECK (fresh IN (0, 1)),
  -- Keys another device shared, sealed, waiting for this device's settings.
  arrived TEXT,
  PRIMARY KEY (provider, family)
) STRICT;
CREATE TABLE "device_sync_mirror" (
  record_id BLOB PRIMARY KEY CHECK (length(record_id) = 16),
  seq INTEGER NOT NULL CHECK (seq >= 0),
  stamp_ms INTEGER NOT NULL,
  stamp_counter INTEGER NOT NULL,
  stamp_device BLOB NOT NULL CHECK (length(stamp_device) = 16),
  -- The item's collection, or the deleted item's.
  collection TEXT NOT NULL,
  -- Both NULL once a member deleted the record.
  schema INTEGER,
  body TEXT,
  -- A deletion the server no longer holds sealed: a bare tombstone took its
  -- place, or nothing did.
  compacted INTEGER NOT NULL DEFAULT 0 CHECK (compacted IN (0, 1)),
  CHECK ((schema IS NULL) = (body IS NULL)),
  CHECK (compacted = 0 OR body IS NULL)
) WITHOUT ROWID;
CREATE TABLE sign_in_holds (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE
) STRICT;
CREATE INDEX idx_messages_gmail_pending_body
  ON messages(account_id, date DESC, id DESC)
  WHERE gm_msgid IS NOT NULL AND body_state = 'none';
CREATE TABLE server_rule_mirrors (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  allowed INTEGER NOT NULL DEFAULT 0,
  -- The digest of the rules last written, as the app compiles them.
  wanted TEXT,
  -- The digest of what the server kept of them, as it gives them back.
  kept TEXT,
  -- The ids of the filters or rules the app keeps there, as JSON.
  ids_json TEXT NOT NULL DEFAULT '[]',
  -- Those of them the app didn't make: a Gmail filter just like one it
  -- wanted was there already, the user's own or another device's. The app
  -- never deletes these.
  shared_json TEXT NOT NULL DEFAULT '[]',
  -- Set while the app writes, so a write cut short is still its own.
  writing INTEGER NOT NULL DEFAULT 0,
  -- The filter the app was making when a write stopped, as JSON, which it
  -- may have made without hearing back.
  pending TEXT,
  -- The provider refused the app right after the user allowed it.
  refused INTEGER NOT NULL DEFAULT 0,
  -- The user let the rules run beside their own filters there, which file
  -- some mail away.
  alongside INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_threads_starred
    ON threads(account_id)
    WHERE starred_count > 0;
CREATE TABLE html_bodies_to_read_again (
  below INTEGER NOT NULL
);
CREATE INDEX idx_attachments_parent ON attachments(parent_id)
  WHERE parent_id IS NOT NULL;
CREATE TABLE jmap_contact_accounts (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  remote_account_id TEXT NOT NULL,
  book_state TEXT,
  card_state TEXT,
  available INTEGER NOT NULL DEFAULT 1 CHECK (available IN (0, 1)),
  last_error TEXT,
  last_synced_at INTEGER
, enabled INTEGER NOT NULL DEFAULT 1
  CHECK (enabled IN (0, 1)));
CREATE TABLE jmap_address_books (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL
    REFERENCES jmap_contact_accounts(account_id) ON DELETE CASCADE,
  remote_id TEXT NOT NULL,
  name TEXT NOT NULL,
  sort_order INTEGER NOT NULL DEFAULT 0,
  is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
  is_subscribed INTEGER NOT NULL DEFAULT 1 CHECK (is_subscribed IN (0, 1)),
  may_write INTEGER NOT NULL DEFAULT 0 CHECK (may_write IN (0, 1)),
  UNIQUE (account_id, remote_id)
);
CREATE TABLE jmap_cards (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL
    REFERENCES jmap_contact_accounts(account_id) ON DELETE CASCADE,
  remote_id TEXT,
  entry_id INTEGER UNIQUE REFERENCES contact_entries(id) ON DELETE CASCADE,
  card TEXT,
  last_error TEXT, dirty INTEGER NOT NULL DEFAULT 0 CHECK (dirty IN (0, 1)), deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1)), revision INTEGER NOT NULL DEFAULT 0, conflict_card TEXT, conflict_document TEXT, conflict_deleted INTEGER NOT NULL DEFAULT 0
  CHECK (conflict_deleted IN (0, 1)), refused TEXT,
  UNIQUE (account_id, remote_id)
);
CREATE TABLE jmap_card_books (
  card_id INTEGER NOT NULL REFERENCES jmap_cards(id) ON DELETE CASCADE,
  book_id INTEGER NOT NULL REFERENCES jmap_address_books(id) ON DELETE CASCADE,
  PRIMARY KEY (card_id, book_id)
) WITHOUT ROWID;
CREATE INDEX idx_jmap_card_books_book ON jmap_card_books(book_id);
CREATE INDEX idx_jmap_cards_dirty ON jmap_cards(account_id) WHERE dirty = 1;
CREATE VIEW contact_directory AS
SELECT e.id, e.name, e.email, e.phone, e.company, e.job_title, e.website,
       e.birthday, e.postal_address, e.notes, e.tags, e.folded, e.is_favorite,
       1 AS is_managed,
       COALESCE(h.send_count, 0) AS send_count,
       COALESCE(h.recv_count, 0) AS recv_count,
       h.last_interacted
FROM contact_entries e
LEFT JOIN (
  SELECT contact_id, SUM(send_count) AS send_count, SUM(recv_count) AS recv_count,
         MAX(last_interacted) AS last_interacted
  FROM (
    SELECT DISTINCT v.contact_id, c.id, c.send_count, c.recv_count, c.last_interacted
    FROM contact_values v JOIN contacts c ON c.email = v.value
    WHERE v.kind = 'EMAIL'
  )
  GROUP BY contact_id
) h ON h.contact_id = e.id
WHERE NOT EXISTS (
  SELECT 1 FROM carddav_objects o
  WHERE o.entry_id = e.id AND o.deleted = 1
    AND o.conflict_vcard IS NULL AND o.conflict_deleted = 0
)
AND NOT EXISTS (
  SELECT 1 FROM jmap_cards j
  WHERE j.entry_id = e.id AND j.deleted = 1
    AND j.conflict_card IS NULL AND j.conflict_deleted = 0
)
UNION ALL
SELECT -c.id, COALESCE(c.name, ''), c.email, '', '', '', '', '', '', '', '',
       COALESCE(c.folded, c.email), 0, 0, c.send_count, c.recv_count, c.last_interacted
FROM contacts c
WHERE NOT EXISTS (
  SELECT 1 FROM contact_values v WHERE v.kind = 'EMAIL' AND v.value = c.email COLLATE NOCASE
);
CREATE TABLE ews_folders (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  ews_id TEXT NOT NULL,
  parent_id TEXT,
  name TEXT NOT NULL DEFAULT '',
  mail INTEGER NOT NULL DEFAULT 0 CHECK (mail IN (0, 1)),
  hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0, 1)),
  PRIMARY KEY (account_id, ews_id)
) WITHOUT ROWID;
CREATE TABLE ews_sync_state (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  folder_state TEXT
);
CREATE UNIQUE INDEX idx_folders_ews_id
  ON folders(account_id, ews_id) WHERE ews_id IS NOT NULL;
CREATE UNIQUE INDEX idx_messages_ews_id
  ON messages(account_id, ews_id) WHERE ews_id IS NOT NULL;
CREATE INDEX idx_messages_ews_pending_body
  ON messages(account_id, date DESC, id DESC)
  WHERE ews_id IS NOT NULL AND body_state = 'none';
CREATE TABLE attachment_messages (
  attachment_id INTEGER PRIMARY KEY REFERENCES attachments(id) ON DELETE CASCADE,
  message TEXT NOT NULL,
  text TEXT NOT NULL
);
CREATE TABLE written_bodies (
  message_id INTEGER PRIMARY KEY REFERENCES message_bodies(message_id) ON DELETE CASCADE,
  text_body TEXT,
  html_body TEXT
);
CREATE INDEX idx_messages_drafts ON messages(thread_id) WHERE is_draft = 1;
CREATE TABLE "carddav_config" (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  base_url TEXT NOT NULL,
  username TEXT NOT NULL,
  principal_url TEXT,
  home_set_url TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  last_error TEXT,
  kind TEXT NOT NULL DEFAULT 'generic' CHECK (kind IN ('generic', 'google', 'microsoft')),
  graph_generation TEXT,
  graph_folder_delta TEXT
);
CREATE TABLE gmail_history_threads (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  thread_id TEXT NOT NULL,
  added TEXT NOT NULL DEFAULT '[]',
  PRIMARY KEY (account_id, thread_id)
) WITHOUT ROWID;
CREATE TABLE "accounts" (
  id INTEGER PRIMARY KEY,
  email TEXT UNIQUE,
  display_name TEXT,
  provider TEXT CHECK (provider IN ('generic', 'gmail', 'microsoft')),
  auth_kind TEXT CHECK (auth_kind IN ('password', 'oauth2', 'device')),
  mail_protocol TEXT NOT NULL
    CHECK (mail_protocol IN ('gmail', 'imap', 'jmap', 'pop3', 'local', 'exchange', 'graph')),
  username TEXT,
  jmap_url TEXT NOT NULL DEFAULT '',
  jmap_account_id TEXT,
  ews_url TEXT NOT NULL DEFAULT '',
  incoming_host TEXT,
  incoming_port INTEGER CHECK (incoming_port BETWEEN 0 AND 65535),
  smtp_host TEXT,
  smtp_port INTEGER CHECK (smtp_port BETWEEN 0 AND 65535),
  sync_state TEXT NOT NULL DEFAULT 'idle',
  sync_error TEXT,
  created_at INTEGER NOT NULL,
  settings_json TEXT,
  sort_order INTEGER NOT NULL DEFAULT 0,
  avatar_url TEXT,
  can_create_top_level_mailbox INTEGER NOT NULL DEFAULT 1
    CHECK (can_create_top_level_mailbox IN (0, 1)),
  caught_up_at INTEGER,
  sync_retry_at INTEGER,
  sync_id TEXT
    CHECK (sync_id IS NULL OR (length(sync_id) = 32 AND sync_id NOT GLOB '*[^0-9a-f]*')),
  jmap_max_delayed_send INTEGER NOT NULL DEFAULT 0
    CHECK (jmap_max_delayed_send >= 0),
  name TEXT CHECK (name IS NULL OR length(name) > 0),
  CHECK ((provider = 'gmail') = (mail_protocol = 'gmail')),
  CHECK (provider <> 'microsoft' OR mail_protocol IN ('imap', 'graph')),
  CHECK (mail_protocol <> 'graph' OR (provider = 'microsoft' AND auth_kind = 'oauth2')),
  CHECK (auth_kind <> 'device' OR mail_protocol = 'exchange'),
  CHECK (mail_protocol NOT IN ('jmap', 'pop3', 'exchange') OR provider = 'generic'),
  CHECK ((mail_protocol = 'exchange') = (ews_url <> '')),
  CHECK ((mail_protocol = 'local') = (email IS NULL)),
  CHECK ((mail_protocol = 'local') = (provider IS NULL)),
  CHECK ((mail_protocol = 'local') = (auth_kind IS NULL)),
  CHECK ((mail_protocol = 'local') = (username IS NULL)),
  CHECK ((mail_protocol = 'local') = (incoming_host IS NULL)),
  CHECK ((mail_protocol = 'local') = (incoming_port IS NULL)),
  CHECK ((mail_protocol = 'local') = (smtp_host IS NULL)),
  CHECK ((mail_protocol = 'local') = (smtp_port IS NULL)),
  CHECK ((mail_protocol = 'local') = (settings_json IS NULL))
);
CREATE INDEX idx_accounts_sort_order ON accounts(sort_order, id);
CREATE UNIQUE INDEX idx_accounts_one_local ON accounts(mail_protocol)
  WHERE mail_protocol = 'local';
CREATE UNIQUE INDEX idx_accounts_sync_id ON accounts(sync_id) WHERE sync_id IS NOT NULL;
CREATE TRIGGER contact_learning_account_created
AFTER INSERT ON accounts
BEGIN
  INSERT INTO contact_learning_state (account_id, outgoing_since, incoming_since)
  VALUES (
    NEW.id,
    0,
    CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)
  );
END;
CREATE TRIGGER accounts_sync_id
AFTER INSERT ON accounts
WHEN NEW.sync_id IS NULL AND NEW.mail_protocol <> 'local'
BEGIN
  UPDATE accounts SET sync_id = lower(hex(randomblob(16))) WHERE id = NEW.id;
END;
CREATE VIEW directory_accounts AS
SELECT o.entry_id AS contact_id, b.account_id
FROM carddav_objects o JOIN carddav_addressbooks b ON b.id = o.addressbook_id
WHERE o.entry_id IS NOT NULL
UNION ALL
SELECT entry_id, account_id FROM jmap_cards WHERE entry_id IS NOT NULL
UNION ALL
SELECT e.id, a.id FROM contact_entries e CROSS JOIN accounts a
WHERE a.mail_protocol <> 'local'
  AND NOT EXISTS (SELECT 1 FROM carddav_objects o WHERE o.entry_id = e.id)
  AND NOT EXISTS (SELECT 1 FROM jmap_cards c WHERE c.entry_id = e.id)
UNION ALL
SELECT -contact_id, account_id FROM contact_accounts;
CREATE TABLE message_id_floor (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    highest_deleted INTEGER NOT NULL DEFAULT 0
);
CREATE TRIGGER messages_record_deleted_id
AFTER DELETE ON messages
BEGIN
    UPDATE message_id_floor
    SET highest_deleted = MAX(highest_deleted, OLD.id)
    WHERE singleton = 1;
END;
CREATE TABLE copied_authentication_results (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  digest BLOB NOT NULL,
  PRIMARY KEY (account_id, digest)
) WITHOUT ROWID;
CREATE TABLE unfinished_recipients (
  draft_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  to_json TEXT NOT NULL,
  cc_json TEXT NOT NULL,
  bcc_json TEXT NOT NULL
);
CREATE TABLE draft_missing_files (
  draft_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  files_json TEXT NOT NULL
);
CREATE TABLE open_messages (
  key TEXT PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  message_json TEXT,
  saved_as INTEGER,
  settled INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX idx_open_messages_account ON open_messages(account_id);
CREATE TABLE open_message_parts (
  key TEXT NOT NULL,
  name TEXT NOT NULL,
  content TEXT NOT NULL,
  PRIMARY KEY (key, name)
);
CREATE TRIGGER attachment_files_insert AFTER INSERT ON attachments BEGIN
    INSERT INTO attachment_files_fts(rowid, filename, media_type, sender, subject)
    SELECT new.id, search_text(new.filename), new.mime_type,
           search_text(COALESCE(m.from_name,'') || ' ' || COALESCE(m.from_addr,'')),
           search_text(m.subject)
    FROM messages m WHERE m.id = new.message_id;
END;
CREATE TRIGGER attachment_files_update AFTER UPDATE OF filename,mime_type,message_id ON attachments BEGIN
    DELETE FROM attachment_files_fts WHERE rowid = old.id;
    INSERT INTO attachment_files_fts(rowid, filename, media_type, sender, subject)
    SELECT new.id, search_text(new.filename), new.mime_type,
           search_text(COALESCE(m.from_name,'') || ' ' || COALESCE(m.from_addr,'')),
           search_text(m.subject)
    FROM messages m WHERE m.id = new.message_id;
END;
CREATE TRIGGER attachment_files_message_update AFTER UPDATE OF from_name,from_addr,subject ON messages BEGIN
    UPDATE attachment_files_fts
    SET sender = search_text(COALESCE(new.from_name,'') || ' ' || COALESCE(new.from_addr,'')),
        subject = search_text(new.subject)
    WHERE rowid IN (SELECT id FROM attachments WHERE message_id = new.id);
END;
CREATE TABLE messages_to_index_again (
  below INTEGER NOT NULL
);
CREATE TABLE ignored_mail (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  -- The message whose replies are ignored. NULL for a conversation.
  replies_to TEXT
);
CREATE INDEX idx_ignored_mail_account ON ignored_mail(account_id);
CREATE UNIQUE INDEX idx_ignored_mail_replies ON ignored_mail(account_id, replies_to)
  WHERE replies_to IS NOT NULL;
CREATE TABLE ignored_message_ids (
  choice_id INTEGER NOT NULL REFERENCES ignored_mail(id) ON DELETE CASCADE,
  message_id TEXT NOT NULL,
  PRIMARY KEY (choice_id, message_id)
) WITHOUT ROWID;
CREATE INDEX idx_ignored_message_ids_message ON ignored_message_ids(message_id);
CREATE TABLE mute_keywords (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  muted INTEGER NOT NULL,
  followed INTEGER NOT NULL,
  -- What the server called the message then. A copy under another name may
  -- have lost its keywords on the way there.
  place TEXT NOT NULL
);
CREATE TABLE text_readings (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  -- "Repair text encoding" may show it another way.
  repairable INTEGER NOT NULL DEFAULT 0,
  -- 1 when its text is stored as a repair reads it, 0 when the user took that
  -- back, and NULL when nobody asked for this copy of it.
  repaired INTEGER,
  -- Its subject and its names were read here from the message itself, so
  -- they stay when its server lists them again.
  own_header INTEGER NOT NULL DEFAULT 0,
  -- Its header as it came, kept until its text says which encoding both
  -- are in.
  header BLOB
);
CREATE TABLE text_repairs (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  original_message_id TEXT NOT NULL,
  PRIMARY KEY (account_id, original_message_id)
) WITHOUT ROWID;
CREATE TABLE text_readings_kept_from (
  below INTEGER NOT NULL
);
CREATE TABLE read_only_here (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE
);
CREATE TABLE list_columns (
  list_key TEXT PRIMARY KEY NOT NULL,
  columns TEXT NOT NULL,
  account_id INTEGER REFERENCES accounts(id) ON DELETE CASCADE,
  folder_id INTEGER REFERENCES folders(id) ON DELETE CASCADE,
  label_id INTEGER REFERENCES labels(id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE TABLE refused_recipients (
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  recipient TEXT NOT NULL COLLATE NOCASE,
  reason TEXT NOT NULL,
  told INTEGER NOT NULL DEFAULT 0 CHECK (told IN (0, 1)),
  PRIMARY KEY (message_id, recipient)
) WITHOUT ROWID;
INSERT INTO labels (id, name, color, keyword, position, is_auto, scope, owner_account_id, origin) VALUES (1, 'Marketing', '#e0708a', 'FlectarMailAutoMarketing', 1000, 1, 'automatic', NULL, 'system');
INSERT INTO labels (id, name, color, keyword, position, is_auto, scope, owner_account_id, origin) VALUES (2, 'News', '#5b9dd9', 'FlectarMailAutoNews', 1001, 1, 'automatic', NULL, 'system');
INSERT INTO labels (id, name, color, keyword, position, is_auto, scope, owner_account_id, origin) VALUES (3, 'Social', '#7bc47f', 'FlectarMailAutoSocial', 1002, 1, 'automatic', NULL, 'system');
INSERT INTO labels (id, name, color, keyword, position, is_auto, scope, owner_account_id, origin) VALUES (4, 'Pitch', '#c9a04e', 'FlectarMailAutoPitch', 1003, 1, 'automatic', NULL, 'system');
INSERT INTO message_id_floor (singleton, highest_deleted) VALUES (1, 0);
