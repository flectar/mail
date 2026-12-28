// All of the app library's thread-local values behind one of the system's keys.
//
// Rust has no thread-local storage of its own on Android and OpenHarmony. Each
// `thread_local!` there takes a pthread key the first time it is used and never
// gives it back. A process has 128, which the system's own libraries need too,
// and the app holds more variables than that. Without a free key Rust ends the
// process.
//
// The build scripts have the linker send the library's calls of the four key
// functions here (--wrap). This does what POSIX asks of them, for up to KEYS
// keys. `__real_` is the system's own function. No code here may use a
// thread_local of Rust.
//
// This can go once Rust keeps its variables behind one key itself
// (https://github.com/rust-lang/rust/pull/156743), or once Android 10 is the
// oldest version we support and Rust uses the system's storage there.
#include <errno.h>
#include <limits.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#define KEYS 4096
// How many values a thread's table grows by, 16 bytes each.
#define STEP 16

typedef void (*destructor_t)(void *);

int __real_pthread_key_create(pthread_key_t *key, destructor_t destructor);
void *__real_pthread_getspecific(pthread_key_t key);
int __real_pthread_setspecific(pthread_key_t key, const void *value);

// `turn` goes up when the key is made and when it is deleted, so it is odd
// while the key is in use. A value counts only with the turn it was set in: a
// new key reads as null in every thread, also when its number was used before.
static struct {
    atomic_uintptr_t turn;
    _Atomic(destructor_t) destructor;
} keys[KEYS];

typedef struct {
    size_t length;
    struct {
        uintptr_t turn;
        void *value;
    } at[];
} table_t;

// Holds each thread's table. It is there before the first key of ours is.
static pthread_key_t tables;
static pthread_once_t once = PTHREAD_ONCE_INIT;
static int error;

static size_t table_size(size_t length) {
    return sizeof(table_t) + length * sizeof(((table_t *)NULL)->at[0]);
}

// Runs the destructors of a thread that ends. The system took the table out of
// `tables` before the call. It goes back in meanwhile, since destructors read
// and set values, which can also move it.
static void thread_ends(void *value) {
    table_t *table = value;
    if (__real_pthread_setspecific(tables, table) != 0) {
        free(table);
        return;
    }
    int called = 1;
    for (int round = 0; called && round < PTHREAD_DESTRUCTOR_ITERATIONS; round++) {
        called = 0;
        table = __real_pthread_getspecific(tables);
        for (size_t i = 0; i < table->length; i++) {
            void *old = table->at[i].value;
            uintptr_t turn = table->at[i].turn;
            if (old == NULL || atomic_load_explicit(&keys[i].turn, memory_order_acquire) != turn) {
                continue;
            }
            destructor_t destructor =
                atomic_load_explicit(&keys[i].destructor, memory_order_acquire);
            // Another thread may have deleted the key and made it anew between
            // the two reads. Then this is not the value's destructor.
            if (destructor == NULL ||
                atomic_load_explicit(&keys[i].turn, memory_order_relaxed) != turn) {
                continue;
            }
            table->at[i].value = NULL;
            destructor(old);
            called = 1;
            table = __real_pthread_getspecific(tables);
        }
    }
    // A destructor of the system's libraries can still call into the app. A
    // value set from now on makes a new table, and the system calls this again.
    __real_pthread_setspecific(tables, NULL);
    free(table);
}

static void make_tables(void) {
    error = __real_pthread_key_create(&tables, thread_ends);
}

int __wrap_pthread_key_create(pthread_key_t *key, destructor_t destructor) {
    pthread_once(&once, make_tables);
    if (error != 0) {
        return error;
    }
    // Rust gives key 0 back and asks for another.
    for (size_t i = 1; i < KEYS; i++) {
        uintptr_t turn = atomic_load_explicit(&keys[i].turn, memory_order_relaxed);
        if ((turn & 1) == 0 && atomic_compare_exchange_strong(&keys[i].turn, &turn, turn + 1)) {
            atomic_store_explicit(&keys[i].destructor, destructor, memory_order_release);
            *key = (pthread_key_t)i;
            return 0;
        }
    }
    return EAGAIN;
}

// The turn of a key in use, or 0.
static inline uintptr_t turn_of(pthread_key_t key) {
    if ((size_t)key >= KEYS) {
        return 0;
    }
    uintptr_t turn = atomic_load_explicit(&keys[key].turn, memory_order_relaxed);
    return turn & 1 ? turn : 0;
}

int __wrap_pthread_key_delete(pthread_key_t key) {
    uintptr_t turn = turn_of(key);
    if (turn == 0 || !atomic_compare_exchange_strong(&keys[key].turn, &turn, turn + 1)) {
        return EINVAL;
    }
    return 0;
}

void *__wrap_pthread_getspecific(pthread_key_t key) {
    uintptr_t turn = turn_of(key);
    if (turn == 0) {
        return NULL;
    }
    table_t *table = __real_pthread_getspecific(tables);
    if (table == NULL || (size_t)key >= table->length || table->at[key].turn != turn) {
        return NULL;
    }
    return table->at[key].value;
}

int __wrap_pthread_setspecific(pthread_key_t key, const void *value) {
    uintptr_t turn = turn_of(key);
    if (turn == 0) {
        return EINVAL;
    }
    table_t *table = __real_pthread_getspecific(tables);
    size_t had = table == NULL ? 0 : table->length;
    if ((size_t)key >= had) {
        if (value == NULL) {
            return 0;
        }
        size_t length = ((size_t)key / STEP + 1) * STEP;
        table_t *larger = malloc(table_size(length));
        if (larger == NULL) {
            return ENOMEM;
        }
        memset(larger, 0, table_size(length));
        if (table != NULL) {
            memcpy(larger, table, table_size(had));
        }
        larger->length = length;
        int refused = __real_pthread_setspecific(tables, larger);
        if (refused != 0) {
            free(larger);
            return refused;
        }
        free(table);
        table = larger;
    }
    table->at[key].turn = turn;
    table->at[key].value = (void *)value;
    return 0;
}
