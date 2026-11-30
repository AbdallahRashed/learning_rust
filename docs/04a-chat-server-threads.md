# Step 4a — Threaded chat server (`crates/chat_server`)

## Goal

Build a TCP application on top of the **kernel's** TCP stack with
`std::net`, using one OS thread per client. This shows TCP from the
application side (accept, read, write, close) and introduces Rust's
concurrency tools. In step 5 we replace the kernel's TCP with our own and
provide the same kind of API.

```sh
cargo run -p chat_server               # listens on 127.0.0.1:7878
nc 127.0.0.1 7878                      # terminal 2: type a name, then chat
nc 127.0.0.1 7878                      # terminal 3
```

```text
Welcome! What's your name?
alice
Hi alice! /who lists users, /quit leaves.
* bob joined
[bob] hey alice
/who
online: alice, bob
```

## Architecture

```text
main ──► serve(listener) ── for each accepted socket ──► thread::spawn(handle_client)

handle_client (reader thread)            write_loop (writer thread)
 ├─ try_clone() the socket ───────────────► owns the 2nd handle
 ├─ mpsc::channel() ── tx ─────── rx ─────► for msg in rx { write_all(msg) }
 ├─ read name, room.join() → Membership    │
 ├─ loop: read_line → broadcast / /who     │
 └─ drop(Membership), drop(tx) ────────────► rx ends → shutdown(Write) → FIN

Room = Arc<Mutex<HashMap<ClientId, Member { name, tx }>>>
```

Why a separate writer thread? If the reader thread wrote to other clients'
sockets directly, one slow client (a full send buffer) would block whoever
is broadcasting. With channels, broadcasting only pushes into in-memory
queues, which never blocks. Each client's writer thread then waits on its
own socket independently.

## Rust concepts in this step

### 1. `thread::spawn` + `move` closures

```rust
thread::spawn(move || handle_client(stream, &room, id));
```

The thread can outlive the function that spawned it, so the closure must
**own** everything it uses (`move`). If you forget `move`, the compiler
says the closure "may outlive borrowed value". In C++ the equivalent
(capturing by reference in `std::thread`) compiles and becomes a
use-after-free at runtime.

### 2. `Send` and `Sync`: thread safety checked by the compiler

`thread::spawn` requires the closure to be `Send` (safe to move to another
thread). These are marker traits the compiler derives automatically:

| Type | Send | Sync | Why |
|------|------|------|-----|
| `TcpStream`, `String`, `Sender<T>` | ✅ | (varies) | owned data |
| `Rc<T>` | ❌ | ❌ | non-atomic refcount |
| `Arc<T>` | ✅ if `T: Send + Sync` | ✅ | atomic refcount |
| `Mutex<T>` | ✅ | ✅ (if `T: Send`) | provides synchronisation |
| `RefCell<T>` | ✅ | ❌ | runtime borrow flag isn't atomic |

Try changing `Arc` to `Rc` in `Room`: the program no longer compiles.
**Data races are compile errors.**

### 3. `Arc<Mutex<T>>`: the mutex owns the data

```rust
members: Arc<Mutex<HashMap<ClientId, Member>>>
let guard = self.members.lock().unwrap();   // MutexGuard<HashMap<..>>
guard.insert(...);                          // only reachable through the guard
```                                         // unlocked when guard is dropped

In C++ the mutex and the data are separate, and only a comment links them:

```cpp
std::mutex m;                       // protects `members` (by convention only)
std::unordered_map<Id, Member> members;
```

In Rust you **cannot** reach the `HashMap` without locking, because the only
path to it is through the `MutexGuard`.

### 4. Mutex poisoning

If a thread panics while holding the lock, the mutex becomes *poisoned* and
later `lock()` calls return `Err`. `Room::lock()` recovers with
`unwrap_or_else(PoisonError::into_inner)` because our map can't be left
half-updated (each change is one `insert` or `remove`). C++ has nothing
similar: an exception thrown while a `lock_guard` is held unlocks the mutex
and leaves no sign that the data may be half-modified.

### 5. Channels (`std::sync::mpsc`)

- `mpsc` = multi-producer, single-consumer. `Sender` is cloned (the room
  holds one per member, the reader holds one), and `Receiver` can't be
  cloned.
- `for msg in rx` ends when **every** `Sender` is dropped. Shutdown is
  driven by ownership: `drop(membership)` removes the room's sender,
  `drop(tx)` removes the last one, the writer drains its queue and exits,
  then sends FIN. There are no flags or condition variables.
- Messages are `Arc<str>`: one allocation shared by all receivers.

### 6. RAII with `Drop`

`Membership` removes the client from the room in its `Drop`. It runs on
every exit path from `handle_client`: `/quit`, client EOF, `?` on an I/O
error, or a panic. This is the same as a C++ destructor. The difference is
that Rust *moves* by default and never runs `Drop` on a moved-from value,
so there's no "moved-from state" to handle.

### 7. Traits must be in scope to call their methods

The first build failed with:

```text
error[E0599]: the method `by_ref` exists for `&mut BufReader<TcpStream>`,
              but its trait bounds were not satisfied
help: trait `Read` which provides `by_ref` is implemented but not in scope
```

`by_ref`/`take` are methods of the `Read` *trait*. Unlike C++ member
functions, trait methods are only callable when the trait is imported
(`use std::io::Read`). As usual, the compiler error names the fix.

### 8. Defensive I/O

`reader.by_ref().take(MAX_LINE).read_line(..)` limits a line to 4 KiB, so a
client that never sends `\n` can't make the server buffer unlimited memory.
`read_line` also rejects invalid UTF-8 with an error, which disconnects
that client only.

## Testing

`tests/chat.rs` binds to port `0` (the OS picks a free port), runs
`serve()` on a background thread and drives two real `TcpStream` clients
with a 5 s read timeout, so a missing message fails the test instead of
hanging. While writing it I found an ordering bug: "joined" was broadcast
*before* the member was inserted, so a client that saw "* bob joined"
couldn't be sure Bob would get the next message. `join()` now inserts
first, then broadcasts.

## C++ comparison

| Concern | C++ (std::thread + BSD sockets) | Rust |
|---------|--------------------------------|------|
| Socket API | `socket/bind/listen/accept`, raw fds, `errno` | `TcpListener::bind`, `incoming()`, `io::Result` |
| Closing sockets | `close(fd)`, easy to leak or double-close | `Drop` closes the fd exactly once |
| Thread captures | `[&]` compiles; dangling at runtime | `move` required; borrow checker enforces it |
| Shared state | `shared_ptr` + separate `std::mutex` | `Arc<Mutex<T>>`: data reachable only via the lock |
| Data races | Undefined behaviour; TSan might catch some | Compile error (`Send`/`Sync`) |
| Thread-safe refcount | `shared_ptr` is *always* atomic | `Rc` (non-atomic) vs `Arc` (atomic): you choose, the compiler checks |
| Channels | None in std (hand-roll with a queue + condvar, or Boost) | `std::sync::mpsc` |
| Panics / exceptions in thread | Uncaught exception ⇒ `std::terminate` (whole process) | Panic ends that thread only; `join()` returns `Err` |

## Limitations (fixed in step 4b)

- One OS thread per client (two, counting the writer): each has an 8 MiB
  stack reservation and a kernel task. That's fine for 100 clients but
  not for 100,000.
- No graceful shutdown: `serve()` loops forever.

## Exercises

1. Add `/nick newname` to rename yourself. Where do you need to lock?
2. Add `/msg bob hi` for private messages.
3. Replace the per-client writer thread with a non-blocking design and see
   how much harder it gets (it's what tokio does for you in 4b).
4. Try replacing `Arc` with `Rc` and read the compiler error carefully.
