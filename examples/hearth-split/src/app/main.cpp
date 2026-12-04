#include <pthread.h>

#include "app/controller.hpp"
#include "logging/logging.hpp"

namespace logging = krn::logging;

int main() {
    logging::init("[%H:%M:%S] %^%l%$ %v", false);
    logging::info("hearth starts");
    // A call into an external package (CMake: find_package(Threads)).
    pthread_setname_np(pthread_self(), "hearth");
    krn::app::Controller controller;
    controller.start();
    controller.run(6);
    logging::info("hearth stops");
    return 0;
}
