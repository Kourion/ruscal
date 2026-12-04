#pragma once
// The project's logging wrapper over spdlog: one shared logger (a singleton)
// and one function per level. Every other module logs through it, so its
// callers must show up whether or not spdlog's headers can be found.

#include <memory>
#include <string>
#include <utility>

#include <spdlog/spdlog.h>

namespace krn::logging {

class Logger {
public:
    // The one logger, made on first use.
    static Logger& instance();

    Logger(const Logger&) = delete;
    Logger& operator=(const Logger&) = delete;

    spdlog::logger& get();

private:
    Logger();

    std::shared_ptr<spdlog::logger> logger_;
};

// Sets the output pattern and the lowest level written.
void init(const std::string& pattern, bool verbose);

template <typename... Args>
void debug(spdlog::format_string_t<Args...> format, Args&&... args) {
    Logger::instance().get().debug(format, std::forward<Args>(args)...);
}

template <typename... Args>
void info(spdlog::format_string_t<Args...> format, Args&&... args) {
    Logger::instance().get().info(format, std::forward<Args>(args)...);
}

template <typename... Args>
void error(spdlog::format_string_t<Args...> format, Args&&... args) {
    Logger::instance().get().error(format, std::forward<Args>(args)...);
}

}  // namespace krn::logging
