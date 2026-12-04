cmake_minimum_required(VERSION 3.20)
project(hearth_split CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
# ruscal reads build/compile_commands.json when it exists.
set(CMAKE_EXPORT_COMPILE_COMMANDS ON)

# External packages: ruscal names the libraries after them.
find_package(Threads REQUIRED)
find_package(spdlog REQUIRED)

# One object library per module. Public headers live in include/<module>,
# sources and private headers in src/<module> and src/<module>/include.
set(HEARTH_OBJECTS)
foreach(module logging util util/math core devices net rules app)
    string(REPLACE "/" "_" target "hearth_${module}")
    file(GLOB sources CONFIGURE_DEPENDS ${CMAKE_SOURCE_DIR}/src/${module}/*.cpp)
    add_library(${target} OBJECT ${sources})
    target_include_directories(${target} PRIVATE
        ${CMAKE_SOURCE_DIR}/include
        ${CMAKE_SOURCE_DIR}/src/${module}/include)
    target_compile_options(${target} PRIVATE -Wall -Wextra)
    target_link_libraries(${target} PRIVATE spdlog::spdlog)
    list(APPEND HEARTH_OBJECTS $<TARGET_OBJECTS:${target}>)
endforeach()

add_executable(hearth ${HEARTH_OBJECTS})
target_link_libraries(hearth PRIVATE Threads::Threads spdlog::spdlog)
