#include "core/event_bus.hpp"

void core::EventBus::subscribe(const std::string& topic, Handler handler) {
    // The handler flows into the container held by the field subscribers_.
    subscribers_[topic].push_back(std::move(handler));
}

void core::EventBus::publish(const Event& event) {
    ++published_;
    auto it = subscribers_.find(event.topic);
    if (it != subscribers_.end()) {
        dispatch(it->second, event);
    }
}

void core::EventBus::dispatch(const std::vector<Handler>& handlers, const Event& event) {
    for (const Handler& handler : handlers) {
        handler(event);  // indirect call through std::function
    }
}

std::size_t core::EventBus::subscriber_count(const std::string& topic) const {
    auto it = subscribers_.find(topic);
    return it == subscribers_.end() ? 0 : it->second.size();
}
