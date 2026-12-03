#include "net/transport.hpp"

#include <string>
#include <vector>

struct transport {
    std::string endpoint;
    message_callback on_message = nullptr;
    void* user = nullptr;
    std::vector<std::string> inbox;
    int polls = 0;
};

namespace {

// Simulates traffic from the network.
void fill_inbox(transport* t) {
    t->inbox.push_back("temp:living:" + std::to_string(14 + (t->polls * 5) % 14));
    if (t->polls % 3 == 0) {
        t->inbox.push_back("cmd:desk:toggle");
    }
}

}  // namespace

extern "C" {

transport* transport_open(const char* endpoint) {
    auto* t = new transport;
    t->endpoint = endpoint;
    return t;
}

void transport_set_callback(transport* t, message_callback callback, void* user) {
    t->on_message = callback;
    t->user = user;
}

int transport_poll(transport* t) {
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

void transport_close(transport* t) {
    delete t;
}

}  // extern "C"
