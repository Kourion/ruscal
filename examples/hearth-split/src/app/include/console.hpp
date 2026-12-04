#pragma once
// Private to the app module.

#include <string>

namespace krn::app {

class Controller;

// One startup step; Controller::start runs a table of them.
using Step = void (*)(Controller&);

void print_line(const std::string& line);

}  // namespace krn::app
