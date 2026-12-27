/* Serves the mounted package of an AppImage.
 *
 * The runtime's own loop answers one request after the other in one thread,
 * and keeps 48 unpacked blocks for as long as the app runs. This file serves
 * the same requests differently:
 *
 * - While the app reads, several threads unpack. Two requests for one block
 *   unpack it once.
 * - Ten seconds after the last request, one thread is left and the memory
 *   for unpacking is given back. The kernel keeps the files' pages itself.
 *   No timer runs until something is read again.
 * - Right after mounting, it can read ahead what every start of the app needs.
 *
 * Everything but file contents is still answered by squashfuse, whose caches
 * have locks only when it is configured with --enable-multithreading.
 */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#define ZSTD_STATIC_LINKING_ONLY

#include "serve.h"

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>
#include <zstd.h>

/* Its configuration comes with its headers. */
#ifndef SQFS_MULTITHREADED
#error "squashfuse needs --enable-multithreading, as several threads use its caches"
#endif

#ifndef SERVE_WITHOUT_MIMALLOC
extern void mi_collect(bool force);
#endif

#ifndef SERVE_THREADS
#define SERVE_THREADS 4
#endif
#ifndef SERVE_BLOCKS
#define SERVE_BLOCKS 24
#endif
#ifndef SERVE_REST_SECONDS
#define SERVE_REST_SECONDS 10
#endif

/* In the package's root. Each line names a part of a file that a start needs:
 * offset, length and path. */
#define AHEAD_LIST ".read-ahead"
#define AHEAD_LIST_MAX (64 * 1024)
/* The kernel reads no more than this at once for FUSE, and leaves out the
 * rest of a longer request. */
#define AHEAD_STEP (128 * 1024)

/* ---- Unpacked blocks ---------------------------------------------------- */

typedef struct {
    uint64_t start;    /* where the block lies in the package, 0 for none */
    uint8_t *data;
    size_t size;
    unsigned users;
    uint64_t used;     /* when it was last asked for, to replace the oldest */
    enum { EMPTY, UNPACKING, READY, FAILED } state;
    bool spare;        /* not in the cache, ends with its request */
} block;

/* What a thread needs to unpack: the packed block and zstd's own memory. */
typedef struct {
    uint8_t *memory;
    ZSTD_DCtx *zstd;
    bool taken;
} unpacker;

static struct {
    sqfs *fs;
    size_t block_size;
    size_t unpacker_size;
    pthread_mutex_t lock;
    pthread_cond_t ready;
    uint64_t clock;
    block blocks[SERVE_BLOCKS];
    unpacker unpackers[SERVE_THREADS];
    uint8_t *memory;   /* of all blocks */
    uint8_t *zeros;    /* what a hole in a file reads as */
} cache = {.lock = PTHREAD_MUTEX_INITIALIZER, .ready = PTHREAD_COND_INITIALIZER};

/* Memory straight from the kernel, which takes no space until it is used. */
static void *pages(size_t size) {
    void *memory = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    return memory == MAP_FAILED ? NULL : memory;
}

static bool cache_open(sqfs *fs) {
    cache.fs = fs;
    cache.block_size = fs->sb.block_size;
    cache.unpacker_size = cache.block_size + ZSTD_estimateDCtxSize();
    cache.memory = pages(cache.block_size * SERVE_BLOCKS);
    cache.zeros = pages(cache.block_size);
    if (!cache.memory || !cache.zeros)
        return false;
    for (size_t i = 0; i < SERVE_BLOCKS; i++)
        cache.blocks[i].data = cache.memory + i * cache.block_size;
    return true;
}

/* There are as many as threads, so one is always free. */
static unpacker *unpacker_take(void) {
    unpacker *found = NULL;
    pthread_mutex_lock(&cache.lock);
    for (size_t i = 0; i < SERVE_THREADS && !found; i++)
        if (!cache.unpackers[i].taken)
            found = &cache.unpackers[i];
    if (found)
        found->taken = true;
    pthread_mutex_unlock(&cache.lock);
    if (found && !found->memory && (found->memory = pages(cache.unpacker_size)))
        /* The packed block comes first, its size is a multiple of 4 KiB. */
        found->zstd = ZSTD_initStaticDCtx(found->memory + cache.block_size, ZSTD_estimateDCtxSize());
    return found;
}

static void unpacker_leave(unpacker *own) {
    pthread_mutex_lock(&cache.lock);
    own->taken = false;
    pthread_mutex_unlock(&cache.lock);
}

static bool read_fully(uint8_t *to, size_t size, off_t at) {
    while (size) {
        ssize_t got = pread(cache.fs->fd, to, size, at);
        if (got < 0 && errno == EINTR)
            continue;
        if (got <= 0)
            return false;
        to += got;
        at += got;
        size -= got;
    }
    return true;
}

static bool unpack(block *into, uint32_t header) {
    bool packed;
    uint32_t size;
    sqfs_data_header(header, &packed, &size);
    off_t at = into->start + cache.fs->offset;
    if (size > cache.block_size)
        return false;
    if (!packed) {
        into->size = size;
        return read_fully(into->data, size, at);
    }
    unpacker *own = unpacker_take();
    if (!own)
        return false;
    bool done = own->memory && read_fully(own->memory, size, at);
    if (done && sqfs_compression(cache.fs) == ZSTD_COMPRESSION && own->zstd) {
        into->size = ZSTD_decompressDCtx(own->zstd, into->data, cache.block_size, own->memory, size);
        done = !ZSTD_isError(into->size);
    } else if (done) {
        into->size = cache.block_size;
        done = cache.fs->decompressor(own->memory, size, into->data, &into->size) == SQFS_OK;
    }
    unpacker_leave(own);
    return done;
}

static void block_leave(block *b) {
    if (b->spare) {
        munmap(b->data, cache.block_size);
        free(b);
        return;
    }
    pthread_mutex_lock(&cache.lock);
    if (--b->users == 0 && b->state == FAILED) {
        b->state = EMPTY;
        b->start = 0;
    }
    pthread_mutex_unlock(&cache.lock);
}

/* The unpacked block that starts there, or NULL. block_leave when done. */
static block *block_take(uint64_t start, uint32_t header) {
    block *found = NULL, *oldest = NULL;
    pthread_mutex_lock(&cache.lock);
    for (size_t i = 0; i < SERVE_BLOCKS && !found; i++) {
        block *b = &cache.blocks[i];
        if (b->state != EMPTY && b->start == start)
            found = b;
        else if (!b->users && (!oldest || b->used < oldest->used))
            oldest = b;
    }
    if (found) {
        found->users++;
        found->used = ++cache.clock;
        while (found->state == UNPACKING)
            pthread_cond_wait(&cache.ready, &cache.lock);
        bool good = found->state == READY;
        pthread_mutex_unlock(&cache.lock);
        if (good)
            return found;
        block_leave(found);
        return NULL;
    }
    if (oldest) {
        *oldest = (block){.start = start, .data = oldest->data, .users = 1, .used = ++cache.clock, .state = UNPACKING};
        pthread_mutex_unlock(&cache.lock);
    } else {
        /* Every block is in use. Waiting for one could wait for ourselves. */
        pthread_mutex_unlock(&cache.lock);
        if (!(oldest = calloc(1, sizeof(block))))
            return NULL;
        oldest->start = start;
        oldest->spare = true;
        if (!(oldest->data = pages(cache.block_size))) {
            free(oldest);
            return NULL;
        }
    }
    bool good = unpack(oldest, header);
    if (!oldest->spare) {
        pthread_mutex_lock(&cache.lock);
        oldest->state = good ? READY : FAILED;
        pthread_cond_broadcast(&cache.ready);
        pthread_mutex_unlock(&cache.lock);
    }
    if (good)
        return oldest;
    block_leave(oldest);
    return NULL;
}

/* Gives back the memory of everything that nobody uses. */
static void cache_empty(void) {
    pthread_mutex_lock(&cache.lock);
    for (size_t i = 0; i < SERVE_BLOCKS; i++) {
        block *b = &cache.blocks[i];
        if (!b->users) {
            madvise(b->data, cache.block_size, MADV_DONTNEED);
            *b = (block){.data = b->data};
        }
    }
    for (size_t i = 0; i < SERVE_THREADS; i++) {
        unpacker *u = &cache.unpackers[i];
        if (!u->taken && u->memory) {
            munmap(u->memory, cache.unpacker_size);
            *u = (unpacker){0};
        }
    }
    pthread_mutex_unlock(&cache.lock);
}

/* ---- Reads -------------------------------------------------------------- */

/* Follows sqfs_read_range, but answers from the unpacked blocks themselves
 * instead of a copy. */
void serve_read(fuse_req_t req, fuse_ino_t ino, size_t size, off_t off, struct fuse_file_info *fi) {
    sqfs *fs = cache.fs;
    sqfs_inode *inode = (sqfs_inode *)(intptr_t)fi->fh;
    size_t block_size = cache.block_size;
    uint64_t file_size = inode->xtra.reg.file_size;
    (void)ino;

    if (off < 0 || (uint64_t)off >= file_size || !size) {
        fuse_reply_buf(req, NULL, 0);
        return;
    }
    if (size > file_size - off)
        size = file_size - off;

    size_t most = size / block_size + 2, pieces = 0, taken = 0, inside = off % block_size;
    struct iovec answer[most];
    block *used[most];
    sqfs_blocklist list;
    bool good = sqfs_blockidx_blocklist(fs, inode, &list, off) == SQFS_OK;

    while (good && size) {
        uint8_t *data;
        size_t held;
        if (list.remain == 0) {
            /* The end of a file shares a block with those of other files. */
            struct squashfs_fragment_entry end;
            block *b = NULL;
            if (inode->xtra.reg.frag_idx != SQUASHFS_INVALID_FRAG
                && sqfs_frag_entry(fs, &end, inode->xtra.reg.frag_idx) == SQFS_OK)
                b = block_take(end.start_block, end.size);
            if (!(good = b != NULL))
                break;
            used[taken++] = b;
            data = b->data + inode->xtra.reg.frag_off;
            held = file_size % block_size;
            if (!(good = inode->xtra.reg.frag_off + held <= b->size))
                break;
        } else {
            if (!(good = sqfs_blocklist_next(&list) == SQFS_OK))
                break;
            if (list.pos + block_size <= (uint64_t)off)
                continue;
            if (list.input_size == 0) {
                data = cache.zeros;
                held = file_size - list.pos < block_size ? file_size - list.pos : block_size;
            } else {
                block *b = block_take(list.block, list.header);
                if (!(good = b != NULL))
                    break;
                used[taken++] = b;
                data = b->data;
                held = b->size;
            }
        }
        if (!(good = held > inside && pieces < most))
            break;
        size_t part = held - inside < size ? held - inside : size;
        answer[pieces++] = (struct iovec){data + inside, part};
        size -= part;
        inside = 0;
    }
    if (good)
        fuse_reply_iov(req, answer, pieces);
    else
        fuse_reply_err(req, EIO);
    while (taken)
        block_leave(used[--taken]);
}

/* ---- Threads ------------------------------------------------------------ */

/* The first thread always answers requests. The keeper runs from the first
 * request after a rest until the next rest, and owns the helpers. */
static struct {
    struct fuse_session *session;
    _Atomic int64_t last;      /* when the last request came, in ms */
    _Atomic bool awake;        /* a keeper runs */
    bool started;              /* `keeper` was started and not joined yet */
    pthread_t keeper;
    pthread_mutex_t lock;
    pthread_cond_t changed;
    bool quit;
    int helpers;
} serving = {.lock = PTHREAD_MUTEX_INITIALIZER};

static int64_t now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

typedef struct {
    pthread_t thread;
    _Atomic bool leave, left;
} helper;

/* Its only purpose is to interrupt a helper that waits for a request. */
static void on_interrupt(int number) {
    (void)number;
}

static void *help(void *argument) {
    helper *own = argument;
    struct fuse_buf buffer = {0};
    while (!own->leave && !fuse_session_exited(serving.session)) {
        int got = fuse_session_receive_buf(serving.session, &buffer);
        if (got == -EINTR || got == -EAGAIN)
            continue;
        if (got <= 0)
            break;
        serving.last = now();
        fuse_session_process_buf(serving.session, &buffer);
    }
    free(buffer.mem);
    own->left = true;
    return NULL;
}

/* Threads that leave signals to the first one, which ends the session. */
static int quiet_thread(pthread_t *thread, void *(*run)(void *), void *argument) {
    sigset_t most, before;
    sigfillset(&most);
    sigdelset(&most, SIGUSR1);
    pthread_sigmask(SIG_SETMASK, &most, &before);
    int failed = pthread_create(thread, NULL, run, argument);
    pthread_sigmask(SIG_SETMASK, &before, NULL);
    return failed;
}

static void *keep(void *argument) {
    helper helpers[SERVE_THREADS] = {0};
    (void)argument;
    for (;;) {
        int count = 0;
        while (count < serving.helpers) {
            helpers[count].leave = helpers[count].left = false;
            if (quiet_thread(&helpers[count].thread, help, &helpers[count]))
                break;
            count++;
        }

        int64_t last = 0;      /* the last request before this rest */
        pthread_mutex_lock(&serving.lock);
        while (!serving.quit && now() - (last = serving.last) < SERVE_REST_SECONDS * 1000) {
            struct timespec until;
            last += SERVE_REST_SECONDS * 1000;
            until.tv_sec = last / 1000;
            until.tv_nsec = last % 1000 * 1000000;
            pthread_cond_timedwait(&serving.changed, &serving.lock, &until);
        }
        bool quit = serving.quit;
        pthread_mutex_unlock(&serving.lock);

        for (int i = 0; i < count; i++)
            helpers[i].leave = true;
        for (int i = 0; i < count; i++) {
            /* A signal can come just before the helper begins to wait. */
            while (!helpers[i].left) {
                pthread_kill(helpers[i].thread, SIGUSR1);
                nanosleep(&(struct timespec){.tv_nsec = 1000000}, NULL);
            }
            pthread_join(helpers[i].thread, NULL);
        }
        if (quit)
            return NULL;
        cache_empty();
#ifndef SERVE_WITHOUT_MIMALLOC
        mi_collect(true);
#endif
        /* From here on the next request starts a keeper, unless one came in
         * the meantime. Then this one goes on, if it isn't replaced yet. */
        serving.awake = false;
        bool asleep = false;
        if (serving.last == last || !atomic_compare_exchange_strong(&serving.awake, &asleep, true))
            return NULL;
    }
}

static void wake(void) {
    bool asleep = false;
    if (serving.awake || !atomic_compare_exchange_strong(&serving.awake, &asleep, true))
        return;
    if (serving.started)
        pthread_join(serving.keeper, NULL);
    serving.started = quiet_thread(&serving.keeper, keep, NULL) == 0;
    if (!serving.started)
        serving.awake = false;
}

/* ---- Reading ahead ------------------------------------------------------ */

/* Asks the kernel for the listed parts, through the mount and thus from the
 * threads above. They are then in memory before the app gets to them. It must
 * not run in a thread that serves, as that would wait for itself. */
static void *read_ahead(void *argument) {
    char *mountpoint = argument, path[PATH_MAX], opened[PATH_MAX] = "";
    char *text = malloc(AHEAD_LIST_MAX), *rest = NULL;
    int list = -1, file = -1;
    ssize_t size = 0;
    if (text && snprintf(path, sizeof path, "%s/%s", mountpoint, AHEAD_LIST) < (int)sizeof path)
        list = open(path, O_RDONLY | O_CLOEXEC);
    if (list != -1) {
        size = read(list, text, AHEAD_LIST_MAX - 1);
        close(list);
    }
    if (size > 0) {
        text[size] = 0;
        for (char *line = strtok_r(text, "\n", &rest); line; line = strtok_r(NULL, "\n", &rest)) {
            unsigned long long from, length;
            int name = 0;
            if (sscanf(line, "%llu %llu %n", &from, &length, &name) < 2 || !name || !line[name])
                continue;
            if (snprintf(path, sizeof path, "%s/%s", mountpoint, line + name) >= (int)sizeof path)
                continue;
            if (strcmp(path, opened)) {
                if (file != -1)
                    close(file);
                file = open(path, O_RDONLY | O_CLOEXEC);
                strcpy(opened, path);
            }
            if (file == -1)
                continue;
            /* A step that begins with a block needs that block alone. */
            unsigned long long end = from + length;
            for (from -= from % AHEAD_STEP; from < end; from += AHEAD_STEP)
                if (readahead(file, from, AHEAD_STEP))
                    break;
        }
    }
    if (file != -1)
        close(file);
    free(text);
    free(mountpoint);
    return NULL;
}

/* ---- The session -------------------------------------------------------- */

/* The kernel hands reads out in turn. With no more of them at once than there
 * are threads, one of the app's waits for a single block, not for all that is
 * read ahead. */
void serve_init(void *data, struct fuse_conn_info *connection) {
    (void)data;
    connection->max_background = serving.helpers + 1;
    connection->congestion_threshold = connection->max_background;
}

int serve_session(struct fuse_session *session, sqfs_ll *ll, const char *mountpoint, bool ahead) {
    struct fuse_buf buffer = {0};
    struct sigaction interrupt = {.sa_handler = on_interrupt};
    pthread_condattr_t monotonic;
    cpu_set_t processors;
    int result = 0;

    if (!cache_open(&ll->fs))
        return -ENOMEM;
    /* A huge page would keep 2 MiB where a few KiB are in use. */
    prctl(PR_SET_THP_DISABLE, 1, 0, 0, 0);
    /* Without SA_RESTART, so that a waiting helper returns. */
    sigaction(SIGUSR1, &interrupt, NULL);
    pthread_condattr_init(&monotonic);
    pthread_condattr_setclock(&monotonic, CLOCK_MONOTONIC);
    pthread_cond_init(&serving.changed, &monotonic);
    pthread_condattr_destroy(&monotonic);

    serving.session = session;
    serving.helpers = SERVE_THREADS - 1;
    if (!sched_getaffinity(0, sizeof processors, &processors) && CPU_COUNT(&processors) < SERVE_THREADS)
        serving.helpers = CPU_COUNT(&processors) - 1;

    if (ahead) {
        /* Not joined: it may wait for an answer that only the unmounting
         * after this function ends. It uses nothing of the session. */
        pthread_t thread;
        char *copy = strdup(mountpoint);
        if (copy && !quiet_thread(&thread, read_ahead, copy))
            pthread_detach(thread);
        else
            free(copy);
    }

    while (!fuse_session_exited(session)) {
        int got = fuse_session_receive_buf(session, &buffer);
        if (got == -EINTR || got == -EAGAIN)
            continue;
        if (got <= 0) {
            result = got;
            break;
        }
        serving.last = now();
        wake();
        fuse_session_process_buf(session, &buffer);
    }
    fuse_session_exit(session);
    if (serving.started) {
        pthread_mutex_lock(&serving.lock);
        serving.quit = true;
        pthread_cond_signal(&serving.changed);
        pthread_mutex_unlock(&serving.lock);
        pthread_join(serving.keeper, NULL);
    }
    free(buffer.mem);
    fuse_session_reset(session);
    return result;
}
