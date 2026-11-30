// A C++20 program using the Rust `ministd` library through its C API.
//
// The C API is wrapped in idiomatic C++: RAII handles (unique_ptr with
// custom deleters) and a template that turns any lambda into a C callback.
#include "ministd.h"

#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <memory>
#include <stdexcept>
#include <string>
#include <thread>
#include <utility>
#include <vector>

namespace ms {

// RAII: the deleter calls the matching *_free, exactly once, on every path.
struct SenderFree { void operator()(MsSender* p) const noexcept { ms_sender_free(p); } };
struct ReceiverFree { void operator()(MsReceiver* p) const noexcept { ms_receiver_free(p); } };
using Sender = std::unique_ptr<MsSender, SenderFree>;
using Receiver = std::unique_ptr<MsReceiver, ReceiverFree>;

inline void check(MsStatus s, const char* what) {
    if (s != MS_OK) throw std::runtime_error(std::string(what) + " failed with status " + std::to_string(s));
}

inline std::pair<Sender, Receiver> channel(std::size_t capacity = 0) {
    MsSender* tx = nullptr;
    MsReceiver* rx = nullptr;
    check(ms_channel_new(capacity, &tx, &rx), "ms_channel_new");
    return {Sender(tx), Receiver(rx)};
}

inline Sender clone(const Sender& tx) { return Sender(ms_sender_clone(tx.get())); }

class Pool {
public:
    explicit Pool(std::size_t threads) : pool_(ms_pool_new(threads)) {
        if (!pool_) throw std::runtime_error("ms_pool_new failed");
    }
    ~Pool() { ms_pool_free(pool_); }  // waits for queued jobs
    Pool(const Pool&) = delete;
    Pool& operator=(const Pool&) = delete;

    // Any callable becomes a C callback: box it on the heap, pass the box as
    // `void*`, and unbox it in a noexcept trampoline on the worker thread.
    template <class F>
    void execute(F f) {
        auto* boxed = new F(std::move(f));
        if (ms_pool_execute(pool_, &trampoline<F>, boxed) != MS_OK) {
            delete boxed;
            throw std::runtime_error("ms_pool_execute failed");
        }
    }

private:
    template <class F>
    static void trampoline(void* arg) noexcept {  // must not throw into Rust
        std::unique_ptr<F> f(static_cast<F*>(arg));
        try {
            (*f)();
        } catch (const std::exception& e) {
            std::fprintf(stderr, "job threw: %s\n", e.what());
        }
    }

    MsPool* pool_;
};

}  // namespace ms

int main() {
    std::printf("using %s from C++\n", ms_version());

    // 1. Channel: 4 C++ producer threads, one consumer (this thread).
    constexpr std::int64_t kProducers = 4, kPerProducer = 25'000;
    std::int64_t sum = 0, count = 0;
    {
        auto [tx, rx] = ms::channel(/*capacity=*/256);  // bounded: backpressure
        std::vector<std::jthread> producers;
        for (std::int64_t p = 0; p < kProducers; ++p) {
            producers.emplace_back([sender = ms::clone(tx), p] {
                for (std::int64_t i = 0; i < kPerProducer; ++i)
                    ms::check(ms_sender_send(sender.get(), p * kPerProducer + i), "send");
            });  // each thread's Sender is freed when its lambda is destroyed
        }
        tx.reset();  // drop our own sender, or recv would never see the end

        std::int64_t value = 0;
        while (ms_receiver_recv(rx.get(), &value) == MS_OK) {
            sum += value;
            ++count;
        }
    }  // jthreads join; the receiver is freed
    const std::int64_t n = kProducers * kPerProducer;
    const bool channel_ok = count == n && sum == n * (n - 1) / 2;
    std::printf("channel: received %lld values, sum %lld -> %s\n",
                static_cast<long long>(count), static_cast<long long>(sum), channel_ok ? "ok" : "WRONG");

    // 2. Thread pool running C++ lambdas (with captures) on Rust worker threads.
    std::atomic<std::int64_t> squares{0};
    {
        ms::Pool pool(4);
        for (std::int64_t i = 1; i <= 100; ++i)
            pool.execute([i, &squares] { squares.fetch_add(i * i, std::memory_order_relaxed); });
        pool.execute([] { throw std::runtime_error("caught in the trampoline, never reaches Rust"); });
    }  // ~Pool joins: every job has run
    const bool pool_ok = squares.load() == 338'350;
    std::printf("pool: sum of squares 1..100 = %lld -> %s\n",
                static_cast<long long>(squares.load()), pool_ok ? "ok" : "WRONG");

    return channel_ok && pool_ok ? EXIT_SUCCESS : EXIT_FAILURE;
}
