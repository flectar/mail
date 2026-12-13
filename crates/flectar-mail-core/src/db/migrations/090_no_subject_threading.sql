-- Mail no longer joins a thread by its subject alone (RFC 8621 section 3),
-- so nothing looks threads up by their base subject any more. The subject
-- itself stays with each thread.
DROP INDEX IF EXISTS idx_threads_subj;
