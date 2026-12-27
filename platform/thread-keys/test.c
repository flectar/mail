// Tests thread_keys.c on the computer it is built on, linked as the app's
// library is (scripts/test-thread-keys.py).
#include <errno.h>
#include <limits.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

int __real_pthread_key_create(pthread_key_t *key, void (*destructor)(void *));
int __real_pthread_setspecific(pthread_key_t key, const void *value);
void *__real_pthread_getspecific(pthread_key_t key);

#define CHECK(what)                                                    \
    do {                                                               \
        if (!(what)) {                                                 \
            fprintf(stderr, "line %d: not so: %s\n", __LINE__, #what); \
            exit(1);                                                   \
        }                                                              \
    } while (0)

enum { MANY = 1000, THREADS = 50 };
static pthread_key_t many[MANY], one, two, plain, far, late, outer;
static atomic_int freed, rounds, seen, late_freed;

static void run(void *(*body)(void *), void *with) {
    pthread_t thread;
    CHECK(pthread_create(&thread, NULL, body, with) == 0);
    CHECK(pthread_join(thread, NULL) == 0);
}

static void free_it(void *value) {
    free(value);
    atomic_fetch_add(&freed, 1);
}

static void *holds_many(void *number) {
    for (int i = 0; i < MANY; i++) CHECK(pthread_getspecific(many[i]) == NULL);
    for (int i = 0; i < MANY; i++) {
        intptr_t *value = malloc(sizeof *value);
        *value = (intptr_t)number * MANY + i;
        CHECK(pthread_setspecific(many[i], value) == 0);
    }
    for (int i = 0; i < MANY; i++) {
        CHECK(*(intptr_t *)pthread_getspecific(many[i]) == (intptr_t)number * MANY + i);
    }
    return NULL;
}

static void a_thousand_keys_in_fifty_threads(void) {
    for (int i = 0; i < MANY; i++) {
        CHECK(pthread_key_create(&many[i], free_it) == 0);
        CHECK(many[i] != 0);
    }
    pthread_t threads[THREADS];
    for (intptr_t t = 0; t < THREADS; t++) {
        CHECK(pthread_create(&threads[t], NULL, holds_many, (void *)t) == 0);
    }
    for (int t = 0; t < THREADS; t++) CHECK(pthread_join(threads[t], NULL) == 0);
    CHECK(atomic_load(&freed) == MANY * THREADS);
}

static void a_number_used_again_reads_as_null(void) {
    pthread_key_t old = many[500];
    CHECK(pthread_setspecific(old, &freed) == 0);
    CHECK(pthread_getspecific(old) == &freed);
    CHECK(pthread_key_delete(old) == 0);
    CHECK(pthread_key_delete(old) == EINVAL);
    CHECK(pthread_getspecific(old) == NULL);
    CHECK(pthread_setspecific(old, &freed) == EINVAL);
    CHECK(pthread_key_create(&many[500], NULL) == 0);
    CHECK(many[500] == old);
    CHECK(pthread_getspecific(old) == NULL);
}

static void *makes_and_deletes(void *unused) {
    (void)unused;
    for (int i = 0; i < 300; i++) {
        pthread_key_t key;
        CHECK(pthread_key_create(&key, NULL) == 0);
        CHECK(pthread_getspecific(key) == NULL);
        CHECK(pthread_setspecific(key, &key) == 0);
        CHECK(pthread_getspecific(key) == &key);
        CHECK(pthread_key_delete(key) == 0);
    }
    return NULL;
}

static void keys_come_and_go_in_many_threads(void) {
    pthread_t threads[THREADS];
    for (int t = 0; t < THREADS; t++) {
        CHECK(pthread_create(&threads[t], NULL, makes_and_deletes, NULL) == 0);
    }
    for (int t = 0; t < THREADS; t++) CHECK(pthread_join(threads[t], NULL) == 0);
}

// Its own value is null by now, and so is any that ran before it.
static void set_again(void *value) {
    CHECK(pthread_getspecific(one) == NULL);
    atomic_fetch_add(&rounds, 1);
    CHECK(pthread_setspecific(one, value) == 0);
}

static void sets_others(void *value) {
    CHECK(pthread_getspecific(two) == NULL);
    // Moves the table while its destructors run, as none was set this far up.
    CHECK(pthread_setspecific(far, malloc(1)) == 0);
    CHECK(pthread_getspecific(plain) == value);
    atomic_fetch_add(&seen, 1);
}

static void *ends_with_values(void *value) {
    CHECK(pthread_setspecific(one, value) == 0);
    CHECK(pthread_setspecific(two, value) == 0);
    CHECK(pthread_setspecific(plain, value) == 0);
    return NULL;
}

static void destructors_may_set_values(void) {
    CHECK(pthread_key_create(&one, set_again) == 0);
    CHECK(pthread_key_create(&two, sets_others) == 0);
    CHECK(pthread_key_create(&plain, NULL) == 0);
    // Enough keys in between that the table for `plain` has no room for `far`.
    pthread_key_t between[40];
    for (int i = 0; i < 40; i++) CHECK(pthread_key_create(&between[i], NULL) == 0);
    CHECK(pthread_key_create(&far, free_it) == 0);
    CHECK(far > plain + 16);
    atomic_store(&freed, 0);
    run(ends_with_values, &one);
    CHECK(atomic_load(&rounds) == PTHREAD_DESTRUCTOR_ITERATIONS);
    CHECK(atomic_load(&seen) == 1);
    CHECK(atomic_load(&freed) == 1);
}

static void frees_late(void *value) {
    CHECK(value == &late);
    atomic_fetch_add(&late_freed, 1);
}

// Stands for a library of the system that calls into the app when the thread
// ends, by when the app's own table is gone.
static void system_ends(void *value) {
    CHECK(pthread_getspecific(late) == NULL);
    CHECK(pthread_setspecific(late, value) == 0);
    CHECK(pthread_getspecific(late) == value);
}

static void *has_a_system_value(void *unused) {
    (void)unused;
    CHECK(pthread_setspecific(plain, &plain) == 0);
    CHECK(__real_pthread_setspecific(outer, &late) == 0);
    return NULL;
}

static void a_value_set_late_is_cleaned_up_too(void) {
    CHECK(pthread_key_create(&late, frees_late) == 0);
    CHECK(__real_pthread_key_create(&outer, system_ends) == 0);
    run(has_a_system_value, NULL);
    CHECK(atomic_load(&late_freed) == 1);
}

static void wrong_keys_are_refused(void) {
    CHECK(pthread_getspecific((pthread_key_t)-1) == NULL);
    CHECK(pthread_setspecific((pthread_key_t)-1, &one) == EINVAL);
    CHECK(pthread_key_delete((pthread_key_t)-1) == EINVAL);
    CHECK(pthread_getspecific(0) == NULL);
    int made = 0;
    pthread_key_t key;
    while (pthread_key_create(&key, NULL) == 0) made++;
    CHECK(made > 1000 && pthread_key_create(&key, NULL) == EAGAIN);
}

static void a_read_takes(void) {
    enum { TIMES = 20000000 };
    struct timespec from, to;
    uintptr_t sum = 0;
    pthread_setspecific(plain, &plain);
    clock_gettime(CLOCK_MONOTONIC, &from);
    for (int i = 0; i < TIMES; i++) sum += (uintptr_t)pthread_getspecific(plain);
    clock_gettime(CLOCK_MONOTONIC, &to);
    double ours = ((to.tv_sec - from.tv_sec) * 1e9 + (to.tv_nsec - from.tv_nsec)) / TIMES;
    __real_pthread_setspecific(outer, &plain);
    clock_gettime(CLOCK_MONOTONIC, &from);
    for (int i = 0; i < TIMES; i++) sum += (uintptr_t)__real_pthread_getspecific(outer);
    clock_gettime(CLOCK_MONOTONIC, &to);
    __real_pthread_setspecific(outer, NULL);
    printf("a read takes %.2f ns, the system's own %.2f ns (%d)\n", ours,
           ((to.tv_sec - from.tv_sec) * 1e9 + (to.tv_nsec - from.tv_nsec)) / TIMES, (int)(sum & 1));
}

int main(int count, char **arguments) {
    (void)arguments;
    a_thousand_keys_in_fifty_threads();
    a_number_used_again_reads_as_null();
    keys_come_and_go_in_many_threads();
    destructors_may_set_values();
    a_value_set_late_is_cleaned_up_too();
    if (count > 1) a_read_takes();
    wrong_keys_are_refused();
    puts("ok");
    return 0;
}
