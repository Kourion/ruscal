cmake_minimum_required(VERSION 3.20)
project(hearth CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
# ruscal reads build/compile_commands.json when it exists.
set(CMAKE_EXPORT_COMPILE_COMMANDS ON)

file(GLOB_RECURSE HEARTH_SOURCES CONFIGURE_DEPENDS
     ${CMAKE_SOURCE_DIR}/app/*.cpp
     ${CMAKE_SOURCE_DIR}/core/*.cpp
     ${CMAKE_SOURCE_DIR}/devices/*.cpp
     ${CMAKE_SOURCE_DIR}/logging/*.cpp
     ${CMAKE_SOURCE_DIR}/net/*.cpp
     ${CMAKE_SOURCE_DIR}/rules/*.cpp
     ${CMAKE_SOURCE_DIR}/util/*.cpp)

# External packages: ruscal names the libraries after them.
find_package(Threads REQUIRED)
find_package(spdlog REQUIRED)

add_executable(hearth ${HEARTH_SOURCES})
target_link_libraries(hearth PRIVATE Threads::Threads spdlog::spdlog)
target_include_directories(hearth PRIVATE ${CMAKE_SOURCE_DIR})
target_compile_options(hearth PRIVATE -Wall -Wextra)
