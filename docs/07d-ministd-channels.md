# Step 7d — Channels: MPSC on our own primitives, and a lock-free oneshot

## Goal

Build `std::sync::mpsc` from the pieces of 7b and 7c, plus a lock-free
one-value channel, and see how ownership encodes protocol rules
("one consumer", "send once", "you get your value back").

```rust
let (tx, rx) = ministd::channel::channel();          // unbounded
let (tx, rx) = ministd::channel::sync_channel(1024);  // bounded: send blocks when full
tx.clone().send(42)?;                                 // many producers
for msg in rx { ... }                                 // ends when every Sender is dropped

let (tx, rx) = ministd::oneshot::oneshot();
tx.send(result);        // consumes tx: can't send twice
rx.recv()?              // consumes rx: one value
```

## Design

### MPSC channel (`channel.rs`)

```text
 Sender ─┐                                                        ┌──► Receiver
 Sender ─┼──► MyArc<Shared { Mutex<State>, not_empty: Condvar, not_full: Condvar }> ─┘
 Sender ─┘          State { queue: VecDeque<T>, senders: usize, receiver_alive: bool }
```

Every piece is our own: `MyArc` (7b), `Mutex` + `Condvar` (7c).

| Event | Effect |
|-------|--------|
| `Sender::clone` | `senders += 1` |
| last `Sender` dropped | `senders == 0` → wake the receiver; `recv` returns `Err` once the queue is empty |
| `Receiver` dropped | `receiver_alive = false` → wake blocked senders; `send` returns `Err(SendError(value))`, giving the value **back** |
| bounded `send` on a full queue | `not_full.wait_while(full && receiver alive)`: backpressure |

### Oneshot (`oneshot.rs`): lock-free

```text
state: EMPTY ──send──► READY ──recv──► TAKEN
         └──sender dropped──► CLOSED
slot:  UnsafeCell<MaybeUninit<T>>     (the state *is* the "initialised?" flag)
```

`send` writes the slot, then `store(READY, Release)` and `futex::wake`.
`recv` does `load(Acquire)`. On `READY` it reads the value; on `EMPTY` it
`futex::wait`s on the state word itself. No mutex at all.

## Three lessons from building it

### 1. Miri found a flaky test

`bounded_channel_applies_backpressure` slept 5 ms and then expected the
producer to have sent 2 messages. Under Miri's scheduler the producer
hadn't run yet (`SENT == 0`). The test assumed timing. Fix: first wait
until 2 sends are done (`yield_now` loop), *then* sleep and check that the
count **stays** 2. That assertion holds however long we wait, and only a
broken channel would let a 3rd send through.

### 2. Waking on every message is 3.5× slower

The first benchmark (4 producers × 250k `u64`, one consumer):

```text
ministd::sync_channel(1024)   591 ms    ← vs std's 112 ms
```

With 4 producers against 1 consumer the queue is usually full, so senders
are usually blocked, and every `recv` called `notify_one` → a futex syscall
per message. The fix is to **wake only on state transitions**: the
receiver only when the queue goes empty → non-empty, senders only when it
goes full → not full. Result: **591 → 167 ms**.

### 3. …but `notify_one` on the transition deadlocks

Waking only *one* sender on full → not full looks sufficient but loses
wake-ups: two senders block on a full queue of capacity 2; the consumer
pops twice, and only the first pop is a transition, so only one sender
wakes. Once the other producers finish, the second sender sleeps forever
while the consumer waits on an empty queue. The regression test
`many_blocked_senders_all_finish` (capacity 2, producers finishing at
different times) proves it:

```text
notify_one on transition:  hung in 25 / 30 runs;  Miri: "error: the evaluated program deadlocked"
notify_all on transition:  0 / 30;                Miri clean over 16 seeds
```

My first version of that test used capacity 1 and *couldn't* fail. With
capacity 1, every pop from a full queue is a transition. So the test has
to create the exact situation that loses the wake-up.

## Benchmark (final)

| Channel | 4 × 250k messages |
|---------|-------------------|
| `ministd::channel` (unbounded) | 109–114 ms |
| `std::sync::mpsc::channel` | 83–93 ms |
| `ministd::sync_channel(1024)` | 164–184 ms |
| `std::sync::mpsc::sync_channel(1024)` | 107–114 ms |

std's channels (based on crossbeam) are lock-free linked blocks and
arrays with spinning backoff; ours is a mutex-protected `VecDeque`. Within
~1.2–1.6× of them is a good result for ~250 lines built on our own locks.

## Rust concepts in this step

### 1. Protocol rules in types

| Rule | How it's enforced |
|------|-------------------|
| one consumer | `Receiver` isn't `Clone`; `PhantomData<Cell<()>>` makes it `!Sync` (a `compile_fail` doctest; verified that removing the marker makes it compile) |
| send a oneshot once | `send(self, ..)` consumes the sender (`compile_fail` doctest: E0382 use of moved value) |
| receive a oneshot once | `recv(self)` |
| don't lose data on a failed send | `SendError<T>(pub T)` hands the value back |

### 2. `Drop` as a communication signal

No `close()` method: dropping the last `Sender` *is* the close. Dropping
the `Receiver` releases blocked senders. Because `Drop` always runs (also
during panics), a crashed producer thread can't leave the consumer
waiting forever.

### 3. `MaybeUninit<T>`

Memory for a `T` that may not be initialised. It's never dropped
automatically, there's no runtime flag, and `write` / `assume_init_read` /
`assume_init_drop` are the explicit operations. The atomic state says
which is valid, and `Inner::drop` drops a value that was sent but never
received (tested with a drop counter).

### 4. Error types that don't over-constrain

`impl<T> Debug for SendError<T>` doesn't require `T: Debug`, so any channel
can use `?` / `unwrap`. All errors implement `std::error::Error`.

## C++ comparison

| | C++ | Rust |
|---|---|---|
| Standard channel | none (until `std::execution` / third-party) | `std::sync::mpsc` (we rebuilt it) |
| One-shot result | `std::promise`/`std::future`: `set_value` twice throws at runtime | `send(self)`: second send doesn't compile |
| Closing | explicit `close()` you can forget | last `Sender` dropped |
| Single consumer | documentation | `!Sync` + not `Clone`, compile-checked |
| Uninitialised storage | `alignas(T) std::byte buf[sizeof(T)]` + placement new + `std::launder` | `MaybeUninit<T>` |
| Lost wake-up / deadlock detection | TSan (data races only), manual stress | Miri detects deadlocks and explores schedules |

## Exercises

1. Add `Sender::try_send` for bounded channels (`Err(Full(value))`).
2. Add `recv_timeout` (needs `Condvar::wait_timeout` from 7c's exercises).
3. Replace the `VecDeque` + mutex with a lock-free ring buffer for the
   bounded channel (single consumer makes the consumer side easy).
4. Make the oneshot `async`: store a `Waker` instead of using a futex
   (step 7f builds the machinery).
