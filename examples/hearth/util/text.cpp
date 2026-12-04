#include "util/text.hpp"

#include "logging/logging.hpp"

namespace krn::util {

static bool is_space(char c) {
    logging::debug("is '{}' a space?", c);
    return c == ' ' || c == '\t' || c == '\n' || c == '\r';
}

static char lower(char c) {
    logging::debug("lower '{}'", c);
    return (c >= 'A' && c <= 'Z') ? static_cast<char>(c - 'A' + 'a') : c;
}

std::string trim(std::string_view text) {
    logging::info("trim {}", text);
    std::size_t begin = 0;
    std::size_t end = text.size();
    while (begin < end && is_space(text[begin])) ++begin;
    while (end > begin && is_space(text[end - 1])) --end;
    return std::string(text.substr(begin, end - begin));
}

std::vector<std::string> split(std::string_view text, char separator) {
    logging::info("split {} at '{}'", text, separator);
    std::vector<std::string> parts;
    std::size_t start = 0;
    for (std::size_t i = 0; i <= text.size(); ++i) {
        if (i == text.size() || text[i] == separator) {
            parts.push_back(trim(text.substr(start, i - start)));
            start = i + 1;
        }
    }
    return parts;
}

std::string join(const std::vector<std::string>& parts, std::string_view separator) {
    logging::info("join {} parts", parts.size());
    std::string out;
    for (std::size_t i = 0; i < parts.size(); ++i) {
        if (i > 0) out += separator;
        out += parts[i];
    }
    return out;
}

std::string join(const std::vector<std::string>& parts) {
    logging::info("join {} parts with commas", parts.size());
    return join(parts, ", ");
}

bool iequals(std::string_view a, std::string_view b) {
    logging::info("compare {} and {}", a, b);
    if (a.size() != b.size()) return false;
    for (std::size_t i = 0; i < a.size(); ++i) {
        if (lower(a[i]) != lower(b[i])) return false;
    }
    return true;
}

}  // namespace krn::util
