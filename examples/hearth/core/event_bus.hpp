#pragma once
// Publish/subscribe hub. Subscribers are type-erased callables (std::function)
// kept in a map of vectors; publish() invokes them indirectly.

#include <functional>
#include <string>
#include <unordered_map>
#include <vector>

namespace krn::core {

struct Event {
    std::string topic;
    std::string payload;
    double value = 0.0;
};

class EventBus {
public:
    using Handler = std::function<void(const Event&)>;

    void subscribe(const std::string& topic, Handler handler);
    void publish(const Event& event);
    std::size_t subscriber_count(const std::string& topic) const;

private:
    void dispatch(const std::vector<Handler>& handlers, const Event& event);

    std::unordered_map<std::string, std::vector<Handler>> subscribers_;
    std::size_t published_ = 0;
};

}  // namespace krn::core
