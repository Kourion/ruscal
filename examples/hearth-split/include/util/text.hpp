#pragma once

#include <string>
#include <string_view>
#include <vector>

namespace krn::util {

std::string trim(std::string_view text);
std::vector<std::string> split(std::string_view text, char separator);
std::string join(const std::vector<std::string>& parts, std::string_view separator);
std::string join(const std::vector<std::string>& parts);  // overload: ", " separator
bool iequals(std::string_view a, std::string_view b);

}  // namespace krn::util
