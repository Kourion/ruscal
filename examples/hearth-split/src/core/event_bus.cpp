#include "core/event_bus.hpp"

#include "logging/logging.hpp"

void krn::core::EventBus::subscribe(const std::string& topic, Handler handler) {
    logging::info("subscribe to {}", topic);
    // The handler flows into the container held by the field subscribers_.
    subscribers_[topic].push_back(std::move(handler));
}

void krn::core::EventBus::publish(const Event& event) {
    logging::info("publish {}: {}", event.topic, event.payload);
    ++published_;
    auto it = subscribers_.find(event.topic);
    if (it != subscribers_.end()) {
        dispatch(it->second, event);
    } else {
        logging::error("nobody subscribed to {}", event.topic);
    }
}

void krn::core::EventBus::dispatch(const std::vector<Handler>& handlers, const Event& event) {
    logging::debug("dispatch {} to {} handlers", event.topic, handlers.size());
    for (const Handler& handler : handlers) {
        handler(event);  // indirect call through std::function
    }
}

std::size_t krn::core::EventBus::subscriber_count(const std::string& topic) const {
    logging::info("count the subscribers to {}", topic);
    auto it = subscribers_.find(topic);
    return it == subscribers_.end() ? 0 : it->second.size();
}
