/* ministd.h: C API of the Rust `ministd` channel and thread pool.
 *
 * Every object is an opaque pointer created by a *_new function and released
 * by the matching *_free function (NULL is accepted everywhere and ignored
 * or reported as MS_NULL_POINTER). Written by hand; tools like cbindgen can
 * generate it from the Rust source.
 */
#ifndef MINISTD_H
#define MINISTD_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Matches `#[repr(C)] enum MsStatus` in Rust. */
typedef enum MsStatus {
    MS_OK = 0,
    MS_DISCONNECTED = 1, /* the other side of the channel is gone */
    MS_NULL_POINTER = 2,
    MS_PANIC = 3         /* a Rust panic was caught at the boundary */
} MsStatus;

typedef struct MsSender MsSender;     /* opaque */
typedef struct MsReceiver MsReceiver; /* opaque */
typedef struct MsPool MsPool;         /* opaque */

const char *ms_version(void);

/* Channel of int64_t. capacity == 0: unbounded; otherwise send blocks when full.
 * Senders may be used from any thread. The receiver is internally locked. */
MsStatus ms_channel_new(size_t capacity, MsSender **out_tx, MsReceiver **out_rx);
MsSender *ms_sender_clone(const MsSender *tx);
MsStatus ms_sender_send(const MsSender *tx, int64_t value);
void ms_sender_free(MsSender *tx); /* last sender freed: receiver drains, then MS_DISCONNECTED */
MsStatus ms_receiver_recv(const MsReceiver *rx, int64_t *out); /* blocks */
void ms_receiver_free(MsReceiver *rx);

/* Thread pool running C callbacks. The callback runs on a worker thread:
 * `arg` must be safe to use there, and the callback must NOT throw
 * (an exception unwinding into Rust is undefined behaviour). */
typedef void (*MsCallback)(void *arg);
MsPool *ms_pool_new(size_t threads); /* NULL if threads == 0 */
MsStatus ms_pool_execute(const MsPool *pool, MsCallback callback, void *arg);
void ms_pool_free(MsPool *pool); /* runs all queued jobs, joins the workers */

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* MINISTD_H */
