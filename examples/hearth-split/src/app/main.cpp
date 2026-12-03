#include <pthread.h>
#include "app/controller.hpp"

int main() {
    // A call into an external package (CMake: find_package(Threads)).
    pthread_setname_np(pthread_self(), "hearth");
    app::Controller controller;
    controller.start();
    controller.run(6);
    return 0;
}
