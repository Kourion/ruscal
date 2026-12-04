#include "logging/logging.hpp"

#include <spdlog/sinks/stdout_color_sinks.h>

namespace krn::logging {

Logger::Logger() : logger_(spdlog::stdout_color_mt("hearth")) {}

Logger& Logger::instance() {
    static Logger logger;  // a function-local static: made once, on first use
    return logger;
}

spdlog::logger& Logger::get() {
    return *logger_;
}

void init(const std::string& pattern, bool verbose) {
    spdlog::logger& logger = Logger::instance().get();
    logger.set_pattern(pattern);
    logger.set_level(verbose ? spdlog::level::debug : spdlog::level::info);
    info("logging with the pattern {}", pattern);
}

}  // namespace krn::logging
