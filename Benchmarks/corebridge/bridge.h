#include <stdint.h>
#include <stddef.h>

// Single-threaded benchmark. Nonempty slices must be valid for the call.
// Release each successful list/fetch exactly once, close each history once.
typedef struct History History;
typedef struct { const uint8_t *ptr; size_t len; } Bytes;
typedef struct { Bytes kind, data; } Flavor;
typedef struct {
    int64_t id, first, last, copies;
    uint8_t title[64], app[16], pin[8], remote, rich;
} Row;
typedef struct { const Row *ptr; size_t len; } Rows;
typedef struct { const Flavor *ptr; size_t len; void *owner; } Flavors;
int bench_open(const char *, size_t capacity, int matched, int probe, History **);
int bench_add(History *, const Flavor *, size_t, Bytes app, int64_t ms, size_t *copied);
int bench_list(History *, Rows *);
int bench_fetch(History *, int64_t id, Flavors *);
int bench_free_rows(Rows);
int bench_free_contents(Flavors);
int bench_close(History *);
