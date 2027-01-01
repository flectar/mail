/* How the AppImage runtime serves the mounted package. See serve.c. */
#ifndef FLECTAR_SERVE_H
#define FLECTAR_SERVE_H

#include <squashfuse/ll.h>
#include <squashfuse/fuseprivate.h>

/* Answers a read. Takes the place of sqfs_ll_op_read. */
void serve_read(fuse_req_t req, fuse_ino_t ino, size_t size, off_t off, struct fuse_file_info *fi);

/* Settles with the kernel how many reads may wait at once. */
void serve_init(void *data, struct fuse_conn_info *connection);

/* Answers requests until the package is unmounted or a signal ends it, as
 * fuse_session_loop does. With `ahead`, it first reads what the package's
 * list names (AHEAD_LIST in serve.c). */
int serve_session(struct fuse_session *session, sqfs_ll *ll, const char *mountpoint, bool ahead);

#endif
