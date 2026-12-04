#include "net/transport.hpp"

#include <string>
#include <vector>

#include "logging/logging.hpp"

struct krn::net::transport {
    std::string endpoint;
    message_callback on_message = nullptr;
    void* user = nullptr;
    std::vector<std::string> inbox;
    int polls = 0;
};

namespace krn::net {
namespace {

// Simulates traffic from the network.
void fill_inbox(transport* t) {
    logging::debug("poll {} of {}", t->polls, t->endpoint);
    t->inbox.push_back("temp:living:" + std::to_string(14 + (t->polls * 5) % 14));
    if (t->polls % 3 == 0) {
        t->inbox.push_back("cmd:desk:toggle");
    }
}

}  // namespace
}  // namespace krn::net

krn::net::transport* krn::net::transport_open(const char* endpoint) {
    logging::info("open {}", endpoint);
    auto* t = new transport;
    t->endpoint = endpoint;
    return t;
}

void krn::net::transport_set_callback(transport* t, message_callback callback, void* user) {
    logging::info("set the callback of {}", t->endpoint);
    t->on_message = callback;
    t->user = user;
}

int krn::net::transport_poll(transport* t) {
    logging::info("poll {}", t->endpoint);
    ++t->polls;
    fill_inbox(t);
    int delivered = 0;
    for (const std::string& message : t->inbox) {
        if (t->on_message != nullptr) {
            t->on_message(message.c_str(), t->user);  // indirect: C callback
            ++delivered;
        }
    }
    t->inbox.clear();
    return delivered;
}

void krn::net::transport_close(transport* t) {
    logging::info("close {}", t->endpoint);
    delete t;
}
